use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::Sizable as _;
use gpui_kit::*;
use querydeck_core::{
    CellValue, ColumnMeta, QueryResult, RowDeleteRequest, RowInsertRequest,
};

const BG_APP: u32 = 0x09090b;
const BG_PANEL: u32 = 0x18181b;
const BORDER: u32 = 0x27272a;
const TEXT_MAIN: u32 = 0xf4f4f5;
const TEXT_MUTED: u32 = 0x71717a;
const SKY: u32 = 0x38bdf8;
const AMBER: u32 = 0xfcd34d;
const RED: u32 = 0xf87171;

pub struct InsertField {
    pub column: String,
    pub data_type: String,
    pub is_pk: bool,
    pub nullable: bool,
    pub input: Entity<InputState>,
}

pub struct InsertRowModalState {
    pub database: String,
    pub table: String,
    pub fields: Vec<InsertField>,
    pub submitting: bool,
    pub error: Option<String>,
}

impl InsertRowModalState {
    pub fn new(
        database: String,
        table: String,
        columns: &[ColumnMeta],
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let fields = columns
            .iter()
            .map(|c| {
                let hint = if c.is_primary_key {
                    "Laisser vide pour AUTO_INCREMENT / DEFAULT".to_string()
                } else if c.nullable {
                    "Vide = DEFAULT · taper NULL pour SQL NULL".to_string()
                } else {
                    format!("Requis ({})", c.data_type)
                };
                InsertField {
                    column: c.name.clone(),
                    data_type: c.data_type.clone(),
                    is_pk: c.is_primary_key,
                    nullable: c.nullable,
                    input: cx.new(|cx| InputState::new(window, cx).placeholder(hint)),
                }
            })
            .collect();

        Self {
            database,
            table,
            fields,
            submitting: false,
            error: None,
        }
    }

    pub fn build_request(&self, cx: &App) -> RowInsertRequest {
        let mut values = Vec::new();
        for f in &self.fields {
            let raw = f.input.read(cx).value().to_string();
            if raw.is_empty() {
                continue;
            }
            if raw.eq_ignore_ascii_case("NULL") && f.nullable {
                values.push((f.column.clone(), None));
            } else {
                values.push((f.column.clone(), Some(raw)));
            }
        }
        RowInsertRequest {
            database: self.database.clone(),
            table: self.table.clone(),
            values,
        }
    }
}

pub fn render_insert_row_modal<V: 'static>(
    modal: &InsertRowModalState,
    cx: &mut Context<V>,
    on_close: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_submit: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> impl IntoElement {
    let preview_sql = format_insert_sql(&modal.build_request(cx));

    div()
        .absolute()
        .inset_0()
        .bg(rgba(0x000000aa))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(560.))
                .max_h(px(640.))
                .rounded_lg()
                .bg(rgb(BG_PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .shadow_xl()
                .flex()
                .flex_col()
                // Header
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_MAIN))
                                .child(format!("Nouvelle ligne — {}.{}", modal.database, modal.table)),
                        )
                        .child(
                            Button::new("ins-close")
                                .small()
                                .label("✕")
                                .on_click(cx.listener(move |this, _, _, cx| on_close(this, cx))),
                        ),
                )
                // Fields
                .child(
                    div()
                        .id("ins-fields-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_2p5()
                        .children(modal.fields.iter().map(|f| {
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .text_xs()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(if f.is_pk {
                                                    AMBER
                                                } else {
                                                    TEXT_MAIN
                                                }))
                                                .child(if f.is_pk {
                                                    format!("* {}", f.column)
                                                } else {
                                                    f.column.clone()
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_color(rgb(TEXT_MUTED))
                                                .child(format!(
                                                    "{}{}",
                                                    f.data_type,
                                                    if f.nullable { " · NULL" } else { "" }
                                                )),
                                        ),
                                )
                                .child(Input::new(&f.input).small())
                        })),
                )
                // Live SQL preview
                .child(
                    div()
                        .px_4()
                        .py_2()
                        .bg(rgb(BG_APP))
                        .border_t_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(SKY))
                                .child("Aperçu SQL"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(AMBER))
                                .child(preview_sql),
                        )
                        .children(modal.error.clone().map(|err| {
                            let err_copy = err.clone();
                            div()
                                .mt_1()
                                .flex()
                                .items_start()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(rgb(RED))
                                        .child(err),
                                )
                                .child(
                                    Button::new("btn-copy-row-err")
                                        .small()
                                        .label("Copier")
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                err_copy.clone(),
                                            ));
                                        })),
                                )
                        })),
                )
                // Footer
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("ins-submit")
                                .primary()
                                .small()
                                .disabled(modal.submitting)
                                .label(if modal.submitting {
                                    "Insertion…"
                                } else {
                                    "Insérer la ligne"
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_submit(this, window, cx);
                                })),
                        ),
                ),
        )
}

pub fn format_insert_sql(req: &RowInsertRequest) -> String {
    if req.values.is_empty() {
        return format!("INSERT INTO `{}`.`{}` DEFAULT VALUES;", req.database, req.table);
    }
    let cols: Vec<String> = req.values.iter().map(|(c, _)| format!("`{c}`")).collect();
    let vals: Vec<String> = req
        .values
        .iter()
        .map(|(_, v)| match v {
            Some(s) => format!("'{}'", s.replace('\'', "''")),
            None => "NULL".into(),
        })
        .collect();
    format!(
        "INSERT INTO `{}`.`{}` ({}) VALUES ({});",
        req.database,
        req.table,
        cols.join(", "),
        vals.join(", ")
    )
}

pub fn format_delete_sql(req: &RowDeleteRequest) -> String {
    let where_clause = req
        .primary_keys
        .iter()
        .map(|(k, v)| {
            if matches!(v, CellValue::Null) {
                format!("`{k}` IS NULL")
            } else {
                format!("`{k}` = {}", cell_to_sql_lit(v))
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    format!(
        "DELETE FROM `{}`.`{}` WHERE {where_clause} LIMIT 1;",
        req.database, req.table
    )
}

pub fn result_to_json(result: &QueryResult) -> String {
    let objects: Vec<serde_json::Value> = result
        .rows
        .iter()
        .map(|row| {
            let mut map = serde_json::Map::new();
            for (i, col) in result.columns.iter().enumerate() {
                let val = match row.get(i) {
                    Some(CellValue::Null) | None => serde_json::Value::Null,
                    Some(CellValue::Bool(b)) => serde_json::Value::Bool(*b),
                    Some(CellValue::Int(n)) => serde_json::Value::Number((*n).into()),
                    Some(CellValue::UInt(n)) => serde_json::Value::Number((*n).into()),
                    Some(CellValue::Float(f)) => serde_json::Number::from_f64(*f)
                        .map(serde_json::Value::Number)
                        .unwrap_or(serde_json::Value::Null),
                    Some(CellValue::Decimal(s))
                    | Some(CellValue::Text(s))
                    | Some(CellValue::Date(s))
                    | Some(CellValue::Timestamp(s)) => serde_json::Value::String(s.clone()),
                    Some(CellValue::Json(s)) => serde_json::from_str(s)
                        .unwrap_or_else(|_| serde_json::Value::String(s.clone())),
                    Some(CellValue::Bytes(n)) => {
                        serde_json::Value::String(format!("<BLOB {n} B>"))
                    }
                };
                map.insert(col.name.clone(), val);
            }
            serde_json::Value::Object(map)
        })
        .collect();
    serde_json::to_string_pretty(&objects).unwrap_or_else(|_| "[]".into())
}

pub fn result_to_sql_inserts(table_name: &str, result: &QueryResult) -> String {
    let cols: Vec<String> = result
        .columns
        .iter()
        .map(|c| format!("`{}`", c.name.replace('`', "``")))
        .collect();
    let col_list = cols.join(", ");
    let mut lines = Vec::with_capacity(result.rows.len());
    for row in &result.rows {
        let vals: Vec<String> = row.iter().map(cell_to_sql_lit).collect();
        lines.push(format!(
            "INSERT INTO `{}` ({col_list}) VALUES ({});",
            table_name.replace('`', "``"),
            vals.join(", ")
        ));
    }
    lines.join("\r\n")
}

fn cell_to_sql_lit(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => "NULL".into(),
        CellValue::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
        CellValue::Int(i) => i.to_string(),
        CellValue::UInt(u) => u.to_string(),
        CellValue::Float(f) => f.to_string(),
        CellValue::Decimal(s) => s.clone(),
        CellValue::Text(s)
        | CellValue::Json(s)
        | CellValue::Date(s)
        | CellValue::Timestamp(s) => format!("'{}'", s.replace('\'', "''")),
        CellValue::Bytes(n) => format!("NULL /* BLOB {n} B */"),
    }
}
