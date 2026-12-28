use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use querydeck_core::{DbEngine, DumpMode, DumpProgress, DumpStats, SchemaTree};

const BG_APP: u32 = 0x09090b;
const BG_PANEL: u32 = 0x18181b;
const BG_ROW_ALT: u32 = 0x1f1f23;
const BORDER: u32 = 0x27272a;
const TEXT_MAIN: u32 = 0xf4f4f5;
const TEXT_MUTED: u32 = 0x71717a;
const SKY: u32 = 0x38bdf8;
const EMERALD: u32 = 0x34d399;
const AMBER: u32 = 0xfcd34d;
const RED: u32 = 0xf87171;

pub struct DumpTableItem {
    pub name: String,
    pub kind: String,
    pub estimated_rows: Option<u64>,
}

pub struct DumpModalState {
    pub database: String,
    pub engine: DbEngine,
    pub tables: Vec<DumpTableItem>,
    pub selected: HashSet<String>,
    pub mode: DumpMode,
    pub include_drop: bool,
    pub running: bool,
    pub cancel_flag: Option<Arc<AtomicBool>>,
    pub progress: Option<DumpProgress>,
    pub error: Option<String>,
    pub done: Option<(String, DumpStats)>,
}

impl DumpModalState {
    pub fn new(database: String, engine: DbEngine, schema: &SchemaTree) -> Self {
        let tables: Vec<DumpTableItem> = schema
            .tables
            .iter()
            .map(|t| DumpTableItem {
                name: t.name.clone(),
                kind: t.kind.clone(),
                estimated_rows: t.estimated_rows,
            })
            .collect();
        let selected: HashSet<String> = tables.iter().map(|t| t.name.clone()).collect();
        Self {
            database,
            engine,
            tables,
            selected,
            mode: DumpMode::SchemaAndData,
            include_drop: true,
            running: false,
            cancel_flag: None,
            progress: None,
            error: None,
            done: None,
        }
    }

    pub fn select_all(&mut self) {
        self.selected = self.tables.iter().map(|t| t.name.clone()).collect();
    }

    pub fn select_none(&mut self) {
        self.selected.clear();
    }

    pub fn toggle_table(&mut self, name: &str) {
        if self.selected.contains(name) {
            self.selected.remove(name);
        } else {
            self.selected.insert(name.to_string());
        }
    }

    pub fn request_cancel(&self) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} o")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} Ko", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} Mo", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub fn render_dump_modal<V: 'static>(
    modal: &DumpModalState,
    cx: &mut Context<V>,
    on_close: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_set_mode: impl Fn(&mut V, DumpMode, &mut Context<V>) + 'static,
    on_toggle_drop: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_select_all: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_select_none: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_toggle_table: impl Fn(&mut V, String, &mut Context<V>) + 'static,
    on_start: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_cancel: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> impl IntoElement {
    let selected_count = modal.selected.len();
    let total_count = modal.tables.len();
    let on_close_header = std::rc::Rc::new(on_close);
    let on_close_footer = on_close_header.clone();
    let on_set_mode = std::rc::Rc::new(on_set_mode);
    let on_toggle_table = std::rc::Rc::new(on_toggle_table);

    let mode_btn = |id: &'static str, label: &'static str, target: DumpMode| {
        let active = modal.mode == target;
        let handler = on_set_mode.clone();
        div()
            .id(id)
            .px_2p5()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(if active { SKY } else { BORDER }))
            .bg(rgb(if active { 0x0c4a6e } else { BG_APP }))
            .text_xs()
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(rgb(if active { 0xe0f2fe } else { TEXT_MAIN }))
            .cursor_pointer()
            .when(!modal.running, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| {
                    handler(this, target, cx);
                }))
            })
            .child(label)
    };

    div()
        .absolute()
        .inset_0()
        .bg(rgba(0x000000bb))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(580.))
                .max_h(px(640.))
                .rounded_lg()
                .bg(rgb(BG_PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .shadow_xl()
                .flex()
                .flex_col()
                .overflow_hidden()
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
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(TEXT_MAIN))
                                        .child("Dump SQL de la base"),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(0x0c4a6e))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(SKY))
                                        .child(format!(
                                            "{} · {}",
                                            modal.engine.display_name(),
                                            modal.database
                                        )),
                                ),
                        )
                        .child(
                            Button::new("dump-close-x")
                                .small()
                                .label("✕")
                                .disabled(modal.running)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    on_close_header(this, cx);
                                })),
                        ),
                )
                // Body
                .child(
                    div()
                        .p_4()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .gap_3()
                        // Mode selector
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_MUTED))
                                        .child("CONTENU DU DUMP"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(mode_btn(
                                            "dump-mode-both",
                                            "Schéma + Données",
                                            DumpMode::SchemaAndData,
                                        ))
                                        .child(mode_btn(
                                            "dump-mode-schema",
                                            "Schéma seul",
                                            DumpMode::SchemaOnly,
                                        ))
                                        .child(mode_btn(
                                            "dump-mode-data",
                                            "Données seules",
                                            DumpMode::DataOnly,
                                        )),
                                ),
                        )
                        // Drop option
                        .when(modal.mode.include_schema(), |el| {
                            el.child(
                                div()
                                    .id("dump-toggle-drop")
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .when(!modal.running, |el| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            on_toggle_drop(this, cx);
                                        }))
                                    })
                                    .child(
                                        div()
                                            .w(px(16.))
                                            .h(px(16.))
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(rgb(if modal.include_drop {
                                                SKY
                                            } else {
                                                BORDER
                                            }))
                                            .bg(rgb(if modal.include_drop {
                                                0x0c4a6e
                                            } else {
                                                BG_APP
                                            }))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_xs()
                                            .text_color(rgb(SKY))
                                            .child(if modal.include_drop { "✓" } else { "" }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(TEXT_MAIN))
                                            .child("Inclure DROP TABLE / VIEW IF EXISTS avant chaque création"),
                                    ),
                            )
                        })
                        // Tables list header + list
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(TEXT_MUTED))
                                                .child(format!(
                                                    "TABLES SÉLECTIONNÉES ({selected_count} / {total_count})"
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Button::new("dump-select-all")
                                                        .small()
                                                        .label("Tout")
                                                        .disabled(modal.running)
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            on_select_all(this, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("dump-select-none")
                                                        .small()
                                                        .label("Aucune")
                                                        .disabled(modal.running)
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            on_select_none(this, cx);
                                                        })),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("dump-tables-scroll")
                                        .h(px(230.))
                                        .overflow_y_scroll()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .bg(rgb(BG_APP))
                                        .p_1()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .children(modal.tables.iter().enumerate().map(|(idx, tbl)| {
                                            let checked = modal.selected.contains(&tbl.name);
                                            let is_view = tbl.kind.eq_ignore_ascii_case("VIEW");
                                            let tbl_name = tbl.name.clone();
                                            let handler = on_toggle_table.clone();
                                            div()
                                                .id(("dump-tbl-row", idx))
                                                .px_2()
                                                .py_1()
                                                .rounded_sm()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .hover(|s| s.bg(rgb(BG_ROW_ALT)))
                                                .cursor_pointer()
                                                .when(!modal.running, |el| {
                                                    el.on_click(cx.listener(move |this, _, _, cx| {
                                                        handler(this, tbl_name.clone(), cx);
                                                    }))
                                                })
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(
                                                            div()
                                                                .w(px(14.))
                                                                .h(px(14.))
                                                                .rounded_sm()
                                                                .border_1()
                                                                .border_color(rgb(if checked {
                                                                    SKY
                                                                } else {
                                                                    BORDER
                                                                }))
                                                                .bg(rgb(if checked {
                                                                    0x0c4a6e
                                                                } else {
                                                                    BG_PANEL
                                                                }))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .text_xs()
                                                                .text_color(rgb(SKY))
                                                                .child(if checked { "✓" } else { "" }),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(rgb(if checked {
                                                                    TEXT_MAIN
                                                                } else {
                                                                    TEXT_MUTED
                                                                }))
                                                                .child(tbl.name.clone()),
                                                        )
                                                        .when(is_view, |el| {
                                                            el.child(
                                                                div()
                                                                    .px_1()
                                                                    .rounded_sm()
                                                                    .bg(rgb(0x3b0764))
                                                                    .text_xs()
                                                                    .text_color(rgb(0xd8b4fe))
                                                                    .child("VIEW"),
                                                            )
                                                        }),
                                                )
                                                .when_some(tbl.estimated_rows, |el, rows| {
                                                    el.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(rgb(TEXT_MUTED))
                                                            .child(format!("~{rows} lignes")),
                                                    )
                                                })
                                        })),
                                ),
                        )
                        // Progress banner
                        .when(modal.running, |el| {
                            let msg = match &modal.progress {
                                Some(p) => format!(
                                    "Dump en cours… table {}/{} ({}) — {} lignes exportées",
                                    p.table_index, p.total_tables, p.current_table, p.rows_dumped
                                ),
                                None => "Préparation du dump SQL…".to_string(),
                            };
                            el.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgb(0x451a03))
                                    .border_1()
                                    .border_color(rgb(AMBER))
                                    .text_xs()
                                    .text_color(rgb(AMBER))
                                    .child(msg),
                            )
                        })
                        // Error banner
                        .when_some(modal.error.as_ref(), |el, err| {
                            let err_copy = err.clone();
                            el.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgb(0x450a0a))
                                    .border_1()
                                    .border_color(rgb(RED))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(rgb(RED))
                                            .child(err.clone()),
                                    )
                                    .child(
                                        Button::new("dump-copy-err")
                                            .small()
                                            .label("Copier")
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    err_copy.clone(),
                                                ));
                                            })),
                                    ),
                            )
                        })
                        // Done banner
                        .when_some(modal.done.as_ref(), |el, (fname, stats)| {
                            el.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgb(0x064e3b))
                                    .border_1()
                                    .border_color(rgb(EMERALD))
                                    .text_xs()
                                    .text_color(rgb(EMERALD))
                                    .child(format!(
                                        "✓ Dump terminé : {fname} — {} table(s), {} ligne(s), {} ({:.2}s)",
                                        stats.tables_dumped,
                                        stats.rows_dumped,
                                        format_bytes(stats.bytes_written),
                                        stats.elapsed_ms as f64 / 1000.0
                                    )),
                            )
                        }),
                )
                // Footer
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .when(modal.running, |el| {
                            el.child(
                                Button::new("dump-cancel-run")
                                    .danger()
                                    .label("Arrêter le dump")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        on_cancel(this, cx);
                                    })),
                            )
                        })
                        .when(!modal.running, |el| {
                            el.child(
                                Button::new("dump-close-btn")
                                    .label(if modal.done.is_some() {
                                        "Fermer"
                                    } else {
                                        "Annuler"
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        on_close_footer(this, cx);
                                    })),
                            )
                            .child(
                                Button::new("dump-start-btn")
                                    .primary()
                                    .disabled(selected_count == 0)
                                    .label("Exporter .sql…")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        on_start(this, cx);
                                    })),
                            )
                        }),
                ),
        )
}
