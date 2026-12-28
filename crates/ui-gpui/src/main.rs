#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod conn_modal;
mod dump_modal;
mod row_modal;
mod sql_editor;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use conn_modal::{render_conn_modal, ConnModalState};
use dump_modal::{render_dump_modal, DumpModalState};
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use querydeck_core::driver::{self, DatabaseDriver};
use querydeck_core::{
    analyze_sql_risk, dump_database, history, is_write_sql, session, snippets, storage,
    CellUpdateRequest, CellValue, ColumnMeta, ConnectionConfig, DatabaseMeta, DbEngine, DumpMode,
    DumpOptions, EnvironmentTag, QueryHistoryEntry, QueryResult, ResultColumn, RowDeleteRequest,
    SavedSession, SavedSnippet, SavedTab, SchemaTree, ServerInfo, SqlRisk, TablePageResult,
};
use row_modal::{
    format_delete_sql, format_insert_sql, render_insert_row_modal, result_to_json,
    result_to_sql_inserts, InsertRowModalState,
};
use sql_editor::{
    extract_statement_at_cursor, format_sql, split_executable_statements, SqlCompletionProvider,
    SqlHighlighter,
};
use uuid::Uuid;

actions!(
    querydeck,
    [
        RunQuery,
        NewTab,
        CloseTab,
        CancelEdit,
        FormatSql,
        OpenSqlFile,
        SaveSqlFile
    ]
);

// Palette (zinc / sky / emerald / amber / red — identical to Tauri dark theme)
const BG_APP: u32 = 0x09090b;
const BG_PANEL: u32 = 0x111114;
const BG_HEADER: u32 = 0x18181b;
const BG_HOVER: u32 = 0x27272a;
const BG_ROW_ALT: u32 = 0x0f0f13;
const BORDER: u32 = 0x27272a;
const TEXT_MAIN: u32 = 0xf4f4f5;
const TEXT_SUB: u32 = 0xa1a1aa;
const TEXT_MUTED: u32 = 0x71717a;
const SKY: u32 = 0x38bdf8;
const EMERALD: u32 = 0x34d399;
const AMBER: u32 = 0xfcd34d;
const RED: u32 = 0xf87171;

#[derive(Clone)]
struct TableContext {
    database: String,
    table: String,
    primary_keys: Vec<String>,
    total_rows: Option<u64>,
    page: usize,
    page_size: usize,
    order_col: Option<String>,
    order_asc: bool,
}

#[derive(Clone)]
struct EditTarget {
    database: String,
    table: String,
    primary_keys: Vec<String>,
}

#[derive(Clone)]
struct PendingEdit {
    column: String,
    primary_keys: Vec<(String, CellValue)>,
    new_value: Option<String>,
}

struct QueryTab {
    id: String,
    title: String,
    sql: String,
    file_path: Option<PathBuf>,
    result: Option<QueryResult>,
    error: Option<String>,
    loading: bool,
    active_query_id: Option<String>,
    table_ctx: Option<TableContext>,
    edit_target: Option<EditTarget>,
    selected_cell: Option<(usize, usize)>,
    pending_edits: HashMap<(usize, usize), PendingEdit>,
}

impl QueryTab {
    fn new(title: impl Into<String>, sql: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            title: title.into(),
            sql: sql.into(),
            file_path: None,
            result: None,
            error: None,
            loading: false,
            active_query_id: None,
            table_ctx: None,
            edit_target: None,
            selected_cell: None,
            pending_edits: HashMap::new(),
        }
    }
}

struct PendingDangerousQuery {
    tab_id: String,
    sql: String,
    reasons: Vec<String>,
    env: EnvironmentTag,
    conn_name: String,
    run_as_script: bool,
}

struct QueryDeckGpui {
    rt: Arc<tokio::runtime::Runtime>,
    saved_connections: Vec<ConnectionConfig>,
    active_connection: Option<ConnectionConfig>,
    driver: Option<Arc<dyn DatabaseDriver>>,
    server_info: Option<ServerInfo>,
    databases: Vec<DatabaseMeta>,
    active_database: String,
    schema: Option<SchemaTree>,
    shared_schema: Arc<RwLock<Option<SchemaTree>>>,
    expanded_tables: HashSet<String>,
    collapsed_groups: HashSet<String>,
    connecting_id: Option<String>,
    connecting_name: Option<String>,
    global_error: Option<String>,

    tabs: Vec<QueryTab>,
    active_tab_idx: usize,
    tab_counter: usize,

    show_history: bool,
    show_snippets: bool,
    show_editor: bool,
    show_pending_sql: bool,
    editor_height: f32,
    resizing_editor: Option<(f32, f32)>,
    history_entries: Vec<QueryHistoryEntry>,
    snippets: Vec<SavedSnippet>,
    toast: Option<String>,
    conn_modal: Option<ConnModalState>,
    dump_modal: Option<DumpModalState>,
    insert_modal: Option<InsertRowModalState>,
    pending_delete: Option<RowDeleteRequest>,
    pending_dangerous_query: Option<PendingDangerousQuery>,

    editor_state: Entity<EditorState>,
    table_filter_state: Entity<InputState>,
    result_filter_state: Entity<InputState>,
    snippet_title_input: Entity<InputState>,
    inline_input: Entity<InputState>,
    editing_cell: Option<(usize, usize)>,
    committing_edits: bool,
    _subscriptions: Vec<Subscription>,
    grid_v_scroll: UniformListScrollHandle,
    grid_h_scroll: ScrollHandle,
    focus_handle: FocusHandle,
}

impl QueryDeckGpui {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to build tokio runtime"),
        );

        let shared_schema: Arc<RwLock<Option<SchemaTree>>> = Arc::new(RwLock::new(None));
        let completion_schema = shared_schema.clone();

        let (tabs, active_tab_idx, tab_counter) = match session::load_session().ok().flatten() {
            Some(saved) if !saved.tabs.is_empty() => {
                let count = saved.tabs.len();
                let restored: Vec<QueryTab> = saved
                    .tabs
                    .into_iter()
                    .map(|t| {
                        let mut qt = QueryTab::new(t.title, t.sql);
                        qt.file_path = t.file_path.map(PathBuf::from);
                        qt
                    })
                    .collect();
                let idx = saved.active_tab_idx.min(count.saturating_sub(1));
                (restored, idx, count + 1)
            }
            _ => (
                vec![QueryTab::new("Requête 1", "SELECT * FROM users LIMIT 50;")],
                0,
                2,
            ),
        };
        let initial_sql = tabs[active_tab_idx].sql.clone();
        let editor_state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).default_value(initial_sql);
            state.set_highlighter_factory(
                Rc::new(|_| Some(Box::new(SqlHighlighter::default()))),
                cx,
            );
            state.set_highlighter("sql", cx);
            state.lsp_mut().completion_provider =
                Some(Rc::new(SqlCompletionProvider::new(completion_schema)));
            state
        });
        let table_filter_state =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filtrer les tables…"));
        let result_filter_state =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filtrer les résultats…"));
        let snippet_title_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Nom du favori…"));
        let inline_input = cx.new(|cx| InputState::new(window, cx));

        let inline_sub = cx.subscribe_in(&inline_input, window, |this, _, ev, _window, cx| {
            match ev {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.finish_inline_edit(true, cx);
                }
                _ => {}
            }
        });

        let saved_connections = storage::list_connections().unwrap_or_default();
        let history_entries = history::list_history(100).unwrap_or_default();
        let saved_snippets = snippets::list_snippets().unwrap_or_default();

        Self {
            rt,
            saved_connections,
            active_connection: None,
            driver: None,
            server_info: None,
            databases: Vec::new(),
            active_database: String::new(),
            schema: None,
            shared_schema,
            expanded_tables: HashSet::new(),
            collapsed_groups: HashSet::new(),
            connecting_id: None,
            connecting_name: None,
            global_error: None,
            tabs,
            active_tab_idx,
            tab_counter,
            show_history: false,
            show_snippets: false,
            show_editor: true,
            show_pending_sql: false,
            editor_height: 220.0,
            resizing_editor: None,
            history_entries,
            snippets: saved_snippets,
            toast: None,
            conn_modal: None,
            dump_modal: None,
            insert_modal: None,
            pending_delete: None,
            pending_dangerous_query: None,
            editor_state,
            table_filter_state,
            result_filter_state,
            snippet_title_input,
            inline_input,
            editing_cell: None,
            committing_edits: false,
            _subscriptions: vec![inline_sub],
            grid_v_scroll: UniformListScrollHandle::new(),
            grid_h_scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
        }
    }

    fn is_read_only(&self) -> bool {
        self.active_connection
            .as_ref()
            .map(|c| c.read_only)
            .unwrap_or(false)
    }

    fn can_edit_active_tab(&self) -> bool {
        self.driver.is_some()
            && !self.is_read_only()
            && self.tabs[self.active_tab_idx]
                .edit_target
                .as_ref()
                .map(|et| !et.primary_keys.is_empty())
                .unwrap_or(false)
    }

    fn open_insert_row_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit_active_tab() {
            return;
        }
        let tab = &self.tabs[self.active_tab_idx];
        let Some(et) = tab.edit_target.clone() else {
            return;
        };
        let columns: Vec<ColumnMeta> = self
            .schema
            .as_ref()
            .and_then(|s| s.tables.iter().find(|t| t.name.eq_ignore_ascii_case(&et.table)))
            .map(|t| t.columns.clone())
            .unwrap_or_else(|| {
                tab.result
                    .as_ref()
                    .map(|r| {
                        r.columns
                            .iter()
                            .map(|c| ColumnMeta {
                                name: c.name.clone(),
                                data_type: c.type_name.clone(),
                                nullable: true,
                                is_primary_key: et.primary_keys.contains(&c.name),
                                default_value: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            });

        self.insert_modal = Some(InsertRowModalState::new(
            et.database,
            et.table,
            &columns,
            window,
            cx,
        ));
        cx.notify();
    }

    fn submit_insert_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(drv), Some(conn)) = (self.driver.clone(), self.active_connection.clone()) else {
            return;
        };
        let Some(modal) = &mut self.insert_modal else {
            return;
        };
        if modal.submitting {
            return;
        }
        let req = modal.build_request(cx);
        let sql_log = format_insert_sql(&req);
        modal.submitting = true;
        modal.error = None;
        let tab_idx = self.active_tab_idx;
        let table_ctx = self.tabs[tab_idx].table_ctx.clone();
        cx.notify();

        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = rt
                .spawn(async move {
                    let start = Instant::now();
                    match drv.insert_row(&req).await {
                        Ok(affected) => {
                            let _ = history::record_history(
                                conn.id,
                                conn.name,
                                Some(req.database),
                                sql_log,
                                start.elapsed().as_millis() as u64,
                                Some(affected as usize),
                                None,
                            );
                            Ok(affected)
                        }
                        Err(e) => {
                            let err_str = e.to_string();
                            let _ = history::record_history(
                                conn.id,
                                conn.name,
                                Some(req.database),
                                sql_log,
                                start.elapsed().as_millis() as u64,
                                None,
                                Some(err_str.clone()),
                            );
                            Err(err_str)
                        }
                    }
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update_in(cx, |app, window, cx| {
                app.history_entries = history::list_history(100).unwrap_or_default();
                match outcome {
                    Ok(affected) => {
                        app.insert_modal = None;
                        app.toast = Some(format!(
                            "Ligne insérée ({affected} ligne affectée · logué dans Historique)"
                        ));
                        if let Some(tc) = table_ctx {
                            app.load_table_page(
                                tab_idx,
                                tc.database,
                                tc.table,
                                tc.page,
                                tc.page_size,
                                tc.order_col,
                                tc.order_asc,
                                window,
                                cx,
                            );
                        } else {
                            app.run_active_query(cx);
                        }
                    }
                    Err(e) => {
                        if let Some(m) = &mut app.insert_modal {
                            m.submitting = false;
                            m.error = Some(e);
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn prepare_delete_selected_row(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit_active_tab() {
            return;
        }
        let tab = &self.tabs[self.active_tab_idx];
        let (Some((r_idx, _)), Some(res), Some(et)) =
            (tab.selected_cell, &tab.result, &tab.edit_target)
        else {
            return;
        };
        let Some(row) = res.rows.get(r_idx) else {
            return;
        };
        let mut pks = Vec::with_capacity(et.primary_keys.len());
        for pk_name in &et.primary_keys {
            if let Some(c_idx) = res.columns.iter().position(|c| &c.name == pk_name) {
                if let Some(val) = row.get(c_idx) {
                    pks.push((pk_name.clone(), val.clone()));
                }
            }
        }
        if pks.is_empty() {
            return;
        }
        self.pending_delete = Some(RowDeleteRequest {
            database: et.database.clone(),
            table: et.table.clone(),
            primary_keys: pks,
        });
        cx.notify();
    }

    fn confirm_delete_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(drv), Some(conn), Some(req)) = (
            self.driver.clone(),
            self.active_connection.clone(),
            self.pending_delete.take(),
        ) else {
            return;
        };
        let sql_log = format_delete_sql(&req);
        let tab_idx = self.active_tab_idx;
        let table_ctx = self.tabs[tab_idx].table_ctx.clone();
        cx.notify();

        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = rt
                .spawn(async move {
                    let start = Instant::now();
                    match drv.delete_row(&req).await {
                        Ok(affected) => {
                            let _ = history::record_history(
                                conn.id,
                                conn.name,
                                Some(req.database),
                                sql_log,
                                start.elapsed().as_millis() as u64,
                                Some(affected as usize),
                                None,
                            );
                            Ok(affected)
                        }
                        Err(e) => {
                            let err_str = e.to_string();
                            let _ = history::record_history(
                                conn.id,
                                conn.name,
                                Some(req.database),
                                sql_log,
                                start.elapsed().as_millis() as u64,
                                None,
                                Some(err_str.clone()),
                            );
                            Err(err_str)
                        }
                    }
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update_in(cx, |app, window, cx| {
                app.history_entries = history::list_history(100).unwrap_or_default();
                match outcome {
                    Ok(affected) => {
                        app.toast = Some(format!(
                            "DELETE exécuté ({affected} ligne supprimée · logué dans Historique)"
                        ));
                        if let Some(tc) = table_ctx {
                            app.load_table_page(
                                tab_idx,
                                tc.database,
                                tc.table,
                                tc.page,
                                tc.page_size,
                                tc.order_col,
                                tc.order_asc,
                                window,
                                cx,
                            );
                        } else {
                            app.run_active_query(cx);
                        }
                    }
                    Err(e) => {
                        app.global_error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn open_dump_modal(&mut self, cx: &mut Context<Self>) {
        let Some(conn) = self.active_connection.as_ref() else {
            return;
        };
        let Some(schema) = self.schema.as_ref() else {
            self.toast = Some("Aucun schéma chargé pour le dump.".into());
            cx.notify();
            return;
        };
        let db = if self.active_database.is_empty() {
            schema.database.clone()
        } else {
            self.active_database.clone()
        };
        self.dump_modal = Some(DumpModalState::new(db, conn.engine, schema));
        cx.notify();
    }

    fn start_database_dump(&mut self, cx: &mut Context<Self>) {
        let (Some(driver), Some(schema), Some(modal)) =
            (self.driver.clone(), self.schema.clone(), self.dump_modal.as_ref())
        else {
            return;
        };
        if modal.running || modal.selected.is_empty() {
            return;
        }

        let safe_db = if modal.database.trim().is_empty() {
            "database".to_string()
        } else {
            modal
                .database
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        };
        let suggested = format!("{safe_db}_dump.sql");
        let start_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let receiver = cx.prompt_for_new_path(&start_dir, Some(&suggested));

        let mut options = DumpOptions::new(
            modal.database.clone(),
            modal.engine,
            modal.selected.iter().cloned().collect(),
        );
        options.mode = modal.mode;
        options.include_drop = modal.include_drop;

        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = receiver.await else {
                return;
            };

            let cancel_flag = Arc::new(AtomicBool::new(false));
            let cancel_for_job = cancel_flag.clone();
            let (prog_tx, mut prog_rx) = tokio::sync::mpsc::unbounded_channel();

            let _ = this.update(cx, |app, cx| {
                if let Some(m) = &mut app.dump_modal {
                    m.running = true;
                    m.error = None;
                    m.done = None;
                    m.progress = None;
                    m.cancel_flag = Some(cancel_flag);
                }
                cx.notify();
            });

            let path_for_job = path.clone();
            let handle = rt.spawn(async move {
                dump_database(
                    driver,
                    &schema,
                    &options,
                    &path_for_job,
                    Some(cancel_for_job),
                    move |prog| {
                        let _ = prog_tx.send(prog);
                    },
                )
                .await
            });

            while let Some(prog) = prog_rx.recv().await {
                let _ = this.update(cx, |app, cx| {
                    if let Some(m) = &mut app.dump_modal {
                        m.progress = Some(prog);
                    }
                    cx.notify();
                });
            }

            let res = handle.await;
            let fname = path
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string());

            let _ = this.update(cx, |app, cx| {
                if let Some(m) = &mut app.dump_modal {
                    m.running = false;
                    m.cancel_flag = None;
                    match res {
                        Ok(Ok(stats)) => {
                            app.toast = Some(format!("Dump exporté : {fname}"));
                            m.done = Some((fname, stats));
                        }
                        Ok(Err(querydeck_core::CoreError::Cancelled)) => {
                            m.error = Some("Dump annulé par l'utilisateur.".into());
                        }
                        Ok(Err(e)) => {
                            m.error = Some(format!("Erreur dump : {e}"));
                        }
                        Err(e) => {
                            m.error = Some(format!("Tâche interrompue : {e}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_results_to_file(&mut self, ext: &'static str, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active_tab_idx];
        let Some(res) = &tab.result else {
            return;
        };
        let table_name = tab
            .edit_target
            .as_ref()
            .map(|et| et.table.clone())
            .unwrap_or_else(|| tab.title.clone());
        let content = match ext {
            "csv" => result_to_csv(res),
            "json" => result_to_json(res),
            "sql" => result_to_sql_inserts(&table_name, res),
            _ => return,
        };
        let suggested = format!("{table_name}.{ext}");
        let start_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let receiver = cx.prompt_for_new_path(&start_dir, Some(&suggested));

        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = receiver.await {
                let write_res = std::fs::write(&path, content);
                let _ = this.update(cx, |app, cx| {
                    match write_res {
                        Ok(()) => {
                            let fname = path
                                .file_name()
                                .map(|f| f.to_string_lossy().to_string())
                                .unwrap_or_else(|| path.display().to_string());
                            app.toast = Some(format!("Exporté : {fname}"));
                        }
                        Err(e) => app.global_error = Some(format!("Erreur export : {e}")),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start_inline_edit(
        &mut self,
        row_idx: usize,
        col_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit_active_tab() {
            return;
        }
        let tab = &self.tabs[self.active_tab_idx];
        let initial_val = if let Some(edit) = tab.pending_edits.get(&(row_idx, col_idx)) {
            edit.new_value.clone().unwrap_or_default()
        } else if let Some(cell) = tab
            .result
            .as_ref()
            .and_then(|r| r.rows.get(row_idx))
            .and_then(|row| row.get(col_idx))
        {
            if matches!(cell, CellValue::Null) {
                String::new()
            } else {
                format_cell(cell)
            }
        } else {
            return;
        };

        self.editing_cell = Some((row_idx, col_idx));
        self.inline_input.update(cx, |input, cx| {
            input.set_value(initial_val, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn stage_cell_edit(
        &mut self,
        row_idx: usize,
        col_idx: usize,
        new_value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let tab = &mut self.tabs[self.active_tab_idx];
        let (Some(res), Some(et)) = (&tab.result, &tab.edit_target) else {
            return;
        };
        if et.primary_keys.is_empty() {
            return;
        }
        let (Some(row), Some(col)) = (res.rows.get(row_idx), res.columns.get(col_idx)) else {
            return;
        };

        let mut pks = Vec::with_capacity(et.primary_keys.len());
        for pk_name in &et.primary_keys {
            if let Some(pk_idx) = res.columns.iter().position(|c| &c.name == pk_name) {
                if let Some(val) = row.get(pk_idx) {
                    pks.push((pk_name.clone(), val.clone()));
                }
            }
        }
        if pks.is_empty() {
            return;
        }

        tab.pending_edits.insert(
            (row_idx, col_idx),
            PendingEdit {
                column: col.name.clone(),
                primary_keys: pks,
                new_value,
            },
        );
        cx.notify();
    }

    fn finish_inline_edit(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some((r_idx, c_idx)) = self.editing_cell.take() else {
            return;
        };
        if save {
            let val = self.inline_input.read(cx).value().to_string();
            self.stage_cell_edit(r_idx, c_idx, Some(val), cx);
        } else {
            cx.notify();
        }
    }

    fn commit_pending_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing_edits {
            return;
        }
        let Some(drv) = self.driver.clone() else {
            return;
        };
        let Some(conn) = self.active_connection.clone() else {
            return;
        };
        let tab = &self.tabs[self.active_tab_idx];
        let Some(et) = tab.edit_target.clone() else {
            return;
        };
        let table_ctx = tab.table_ctx.clone();
        if tab.pending_edits.is_empty() {
            return;
        }

        let requests: Vec<CellUpdateRequest> = tab
            .pending_edits
            .values()
            .map(|e| CellUpdateRequest {
                database: et.database.clone(),
                table: et.table.clone(),
                primary_keys: e.primary_keys.clone(),
                column: e.column.clone(),
                new_value: e.new_value.clone(),
            })
            .collect();
        let count = requests.len();
        let tab_idx = self.active_tab_idx;
        let tab_id = tab.id.clone();

        self.committing_edits = true;
        self.editing_cell = None;
        self.show_pending_sql = false;
        cx.notify();

        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = rt
                .spawn(async move {
                    let mut total_affected: u64 = 0;
                    for req in &requests {
                        let sql_log = format_update_sql(req);
                        let start = Instant::now();
                        match drv.update_cell(req).await {
                            Ok(affected) => {
                                total_affected += affected;
                                let _ = history::record_history(
                                    conn.id.clone(),
                                    conn.name.clone(),
                                    Some(req.database.clone()),
                                    sql_log,
                                    start.elapsed().as_millis() as u64,
                                    Some(affected as usize),
                                    None,
                                );
                            }
                            Err(e) => {
                                let err_str = e.to_string();
                                let _ = history::record_history(
                                    conn.id.clone(),
                                    conn.name.clone(),
                                    Some(req.database.clone()),
                                    sql_log,
                                    start.elapsed().as_millis() as u64,
                                    None,
                                    Some(err_str.clone()),
                                );
                                return Err(err_str);
                            }
                        }
                    }
                    Ok::<_, String>((count, total_affected))
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update_in(cx, |app, window, cx| {
                app.committing_edits = false;
                app.history_entries = history::list_history(100).unwrap_or_default();
                match outcome {
                    Ok((n, affected)) => {
                        if let Some(t) = app.tabs.iter_mut().find(|t| t.id == tab_id) {
                            t.pending_edits.clear();
                        }
                        app.toast = Some(format!(
                            "{n} UPDATE exécuté(s) · {affected} ligne(s) affectée(s) (logué dans Historique)"
                        ));
                        if let Some(tc) = table_ctx {
                            app.load_table_page(
                                tab_idx,
                                tc.database.clone(),
                                tc.table.clone(),
                                tc.page,
                                tc.page_size,
                                tc.order_col.clone(),
                                tc.order_asc,
                                window,
                                cx,
                            );
                        } else {
                            app.run_active_query(cx);
                        }
                    }
                    Err(e) => {
                        app.global_error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn refresh_saved_connections(&mut self) {
        self.saved_connections = storage::list_connections().unwrap_or_default();
    }

    fn browse_tnsnames_file(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choisir un fichier tnsnames.ora".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |app, cx| {
                        if let Some(m) = &mut app.conn_modal {
                            m.load_tns_from_path(path);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn test_modal_connection(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.conn_modal else {
            return;
        };
        let cfg = match modal.to_config(cx) {
            Ok(mut c) => {
                if let Err(e) = storage::resolve_password_if_needed(&mut c) {
                    modal.test_result = Some(Err(e.to_string()));
                    cx.notify();
                    return;
                }
                c
            }
            Err(e) => {
                modal.test_result = Some(Err(e));
                cx.notify();
                return;
            }
        };

        modal.testing = true;
        modal.test_result = None;
        cx.notify();

        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let drv = driver::connect(&cfg).await.map_err(|e| e.to_string())?;
                    let info = drv.server_info().await.map_err(|e| e.to_string())?;
                    drv.close().await;
                    Ok::<_, String>(format!(
                        "Connexion OK — {} {}",
                        info.engine.display_name(),
                        info.version
                    ))
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update(cx, |app, cx| {
                if let Some(m) = &mut app.conn_modal {
                    m.testing = false;
                    m.test_result = Some(res);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_modal_connection(&mut self, connect_now: bool, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.conn_modal else {
            return;
        };
        let cfg = match modal.to_config(cx) {
            Ok(c) => c,
            Err(e) => {
                modal.test_result = Some(Err(e));
                cx.notify();
                return;
            }
        };

        match storage::save_connection(cfg) {
            Ok(saved) => {
                self.conn_modal = None;
                self.refresh_saved_connections();
                if connect_now {
                    self.connect_saved(saved, cx);
                } else {
                    cx.notify();
                }
            }
            Err(e) => {
                if let Some(m) = &mut self.conn_modal {
                    m.test_result = Some(Err(e.to_string()));
                }
                cx.notify();
            }
        }
    }

    fn delete_saved_connection(&mut self, id: String, cx: &mut Context<Self>) {
        let _ = storage::delete_connection(&id);
        if self
            .active_connection
            .as_ref()
            .map(|a| a.id == id)
            .unwrap_or(false)
        {
            self.disconnect(cx);
        }
        self.refresh_saved_connections();
        cx.notify();
    }

    fn sync_editor_to_active_tab(&mut self, cx: &App) {
        let current = self.editor_state.read(cx).value().to_string();
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            tab.sql = current;
        }
    }

    fn load_active_tab_into_editor(&self, window: &mut Window, cx: &mut App) {
        let sql = self
            .tabs
            .get(self.active_tab_idx)
            .map(|t| t.sql.clone())
            .unwrap_or_default();
        self.editor_state.update(cx, |state, cx| {
            state.set_value(sql, window, cx);
        });
    }

    fn persist_session(&self) {
        let saved = SavedSession {
            tabs: self
                .tabs
                .iter()
                .map(|t| SavedTab {
                    title: t.title.clone(),
                    sql: t.sql.clone(),
                    file_path: t.file_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                })
                .collect(),
            active_tab_idx: self.active_tab_idx,
        };
        let _ = session::save_session(&saved);
    }

    fn open_sql_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Ouvrir un script SQL (.sql)".into()),
        });
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                if let Some(path) = paths.into_iter().next() {
                    let read_res = std::fs::read(&path)
                        .map(|bytes| String::from_utf8_lossy(&bytes).to_string());
                    let _ = cx.update_window(win_handle, |_, window, cx| {
                        let _ = this.update(cx, |app, cx| match read_res {
                            Ok(content) => {
                                let fname = path
                                    .file_name()
                                    .map(|f| f.to_string_lossy().to_string())
                                    .unwrap_or_else(|| "script.sql".to_string());
                                let idx = app.add_tab(Some(fname.clone()), content, window, cx);
                                app.tabs[idx].file_path = Some(path);
                                app.persist_session();
                                app.toast = Some(format!("Ouvert : {fname}"));
                                cx.notify();
                            }
                            Err(e) => {
                                app.global_error = Some(format!("Impossible d'ouvrir le fichier : {e}"));
                                cx.notify();
                            }
                        });
                    });
                }
            }
        })
        .detach();
    }

    fn save_sql_file(&mut self, cx: &mut Context<Self>) {
        self.sync_editor_to_active_tab(cx);
        let tab = &self.tabs[self.active_tab_idx];
        let sql = tab.sql.clone();
        let tab_id = tab.id.clone();

        if let Some(path) = tab.file_path.clone() {
            match std::fs::write(&path, sql) {
                Ok(()) => {
                    let fname = path
                        .file_name()
                        .map(|f| f.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    self.persist_session();
                    self.toast = Some(format!("Enregistré : {fname}"));
                }
                Err(e) => {
                    self.global_error = Some(format!("Erreur d'enregistrement : {e}"));
                }
            }
            cx.notify();
            return;
        }

        let clean_title: String = tab
            .title
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect();
        let suggested = if clean_title.to_ascii_lowercase().ends_with(".sql") {
            clean_title
        } else if clean_title.is_empty() {
            "requete.sql".to_string()
        } else {
            format!("{clean_title}.sql")
        };
        let start_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let receiver = cx.prompt_for_new_path(&start_dir, Some(&suggested));

        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = receiver.await {
                let write_res = std::fs::write(&path, sql);
                let _ = this.update(cx, |app, cx| match write_res {
                    Ok(()) => {
                        let fname = path
                            .file_name()
                            .map(|f| f.to_string_lossy().to_string())
                            .unwrap_or_else(|| path.display().to_string());
                        if let Some(t) = app.tabs.iter_mut().find(|t| t.id == tab_id) {
                            t.file_path = Some(path);
                            t.title = fname.clone();
                        }
                        app.persist_session();
                        app.toast = Some(format!("Enregistré : {fname}"));
                        cx.notify();
                    }
                    Err(e) => {
                        app.global_error = Some(format!("Erreur d'enregistrement : {e}"));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn save_current_tab_as_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_editor_to_active_tab(cx);
        let tab = &self.tabs[self.active_tab_idx];
        let sql = tab.sql.trim().to_string();
        if sql.is_empty() {
            return;
        }
        let custom_title = self.snippet_title_input.read(cx).value().trim().to_string();
        let title = if !custom_title.is_empty() {
            custom_title
        } else {
            tab.title.clone()
        };
        let engine = self.active_connection.as_ref().map(|c| c.engine);
        match snippets::save_snippet(title.clone(), sql, engine) {
            Ok(_) => {
                self.snippets = snippets::list_snippets().unwrap_or_default();
                self.snippet_title_input.update(cx, |inp, cx| {
                    inp.set_value(String::new(), window, cx);
                });
                self.toast = Some(format!("Favori enregistré : {title}"));
            }
            Err(e) => {
                self.global_error = Some(format!("Erreur favori : {e}"));
            }
        }
        cx.notify();
    }

    fn delete_saved_snippet(&mut self, id: String, cx: &mut Context<Self>) {
        let _ = snippets::delete_snippet(&id);
        self.snippets = snippets::list_snippets().unwrap_or_default();
        cx.notify();
    }

    fn switch_tab(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx >= self.tabs.len() || idx == self.active_tab_idx {
            return;
        }
        self.sync_editor_to_active_tab(cx);
        self.active_tab_idx = idx;
        self.load_active_tab_into_editor(window, cx);
        self.persist_session();
        cx.notify();
    }

    fn add_tab(
        &mut self,
        title: Option<String>,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        self.sync_editor_to_active_tab(cx);
        let title = title.unwrap_or_else(|| {
            let n = self.tab_counter;
            self.tab_counter += 1;
            format!("Requête {n}")
        });
        self.tabs.push(QueryTab::new(title, sql));
        self.active_tab_idx = self.tabs.len() - 1;
        self.load_active_tab_into_editor(window, cx);
        self.persist_session();
        cx.notify();
        self.active_tab_idx
    }

    fn close_tab(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            self.tabs[0].sql.clear();
            self.tabs[0].file_path = None;
            self.tabs[0].result = None;
            self.tabs[0].error = None;
            self.load_active_tab_into_editor(window, cx);
            self.persist_session();
            cx.notify();
            return;
        }
        self.sync_editor_to_active_tab(cx);
        self.tabs.remove(idx);
        if self.active_tab_idx >= self.tabs.len() {
            self.active_tab_idx = self.tabs.len() - 1;
        }
        self.load_active_tab_into_editor(window, cx);
        self.persist_session();
        cx.notify();
    }

    fn connect_saved(&mut self, conn: ConnectionConfig, cx: &mut Context<Self>) {
        if self.connecting_id.as_deref() == Some(conn.id.as_str()) {
            return;
        }
        self.connecting_id = Some(conn.id.clone());
        self.connecting_name = Some(conn.name.clone());
        self.global_error = None;
        cx.notify();

        let rt = self.rt.clone();
        let conn_clone = conn.clone();
        let target_id = conn.id.clone();

        cx.spawn(async move |this, cx| {
            let outcome = rt
                .spawn(async move {
                    let full_cfg = storage::get_connection_with_secret(&conn_clone.id)
                        .map_err(|e| e.to_string())?;
                    let drv = driver::connect(&full_cfg)
                        .await
                        .map_err(|e| e.to_string())?;
                    let info = drv.server_info().await.map_err(|e| e.to_string())?;
                    let dbs = drv.list_databases().await.unwrap_or_default();
                    Ok::<_, String>((drv, info, dbs))
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update(cx, |app, cx| {
                // Ignore stale results if user clicked another connection in the meantime
                if app.connecting_id.as_deref() != Some(target_id.as_str()) {
                    if let Ok((drv, _, _)) = outcome {
                        app.rt.spawn(async move {
                            drv.close().await;
                        });
                    }
                    return;
                }

                app.connecting_id = None;
                app.connecting_name = None;

                match outcome {
                    Ok((drv, info, dbs)) => {
                        if let Some(old) = app.driver.replace(drv) {
                            app.rt.spawn(async move {
                                old.close().await;
                            });
                        }
                        let target_db = info
                            .current_database
                            .clone()
                            .or_else(|| conn.database.clone())
                            .or_else(|| dbs.first().map(|d| d.name.clone()))
                            .unwrap_or_default();
                        app.active_connection = Some(conn);
                        app.server_info = Some(info);
                        app.databases = dbs;
                        if !target_db.is_empty() {
                            app.select_database(target_db, cx);
                        }
                    }
                    Err(e) => {
                        app.global_error = Some(format!(
                            "Échec de connexion à « {} » : {e}",
                            conn.name
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_schema(&mut self, schema: Option<SchemaTree>) {
        if let Ok(mut guard) = self.shared_schema.write() {
            *guard = schema.clone();
        }
        self.schema = schema;
    }

    fn format_active_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_editor_to_active_tab(cx);
        let formatted = format_sql(&self.tabs[self.active_tab_idx].sql);
        self.tabs[self.active_tab_idx].sql = formatted;
        self.load_active_tab_into_editor(window, cx);
        self.toast = Some("SQL formaté".into());
        cx.notify();
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.driver.take() {
            self.rt.spawn(async move {
                old.close().await;
            });
        }
        self.active_connection = None;
        self.server_info = None;
        self.databases.clear();
        self.active_database.clear();
        self.set_schema(None);
        self.expanded_tables.clear();
        cx.notify();
    }

    fn refresh_schema_and_databases(&mut self, cx: &mut Context<Self>) {
        let Some(drv) = self.driver.clone() else {
            return;
        };
        let active_db = self.active_database.clone();
        let rt = self.rt.clone();

        cx.spawn(async move |this, cx| {
            let active_db_task = active_db.clone();
            let res = rt
                .spawn(async move {
                    let dbs = drv.list_databases().await.map_err(|e| e.to_string())?;
                    let tree = if !active_db_task.is_empty() {
                        Some(
                            drv.get_schema_tree(&active_db_task)
                                .await
                                .map_err(|e| e.to_string())?,
                        )
                    } else {
                        None
                    };
                    Ok::<_, String>((dbs, tree))
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update(cx, |app, cx| {
                match res {
                    Ok((dbs, tree)) => {
                        app.databases = dbs;
                        if app.active_database == active_db {
                            if let Some(t) = tree {
                                app.set_schema(Some(t));
                            }
                        }
                        app.toast = Some("Schéma actualisé".into());
                    }
                    Err(e) => app.global_error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_database(&mut self, db: String, cx: &mut Context<Self>) {
        let Some(drv) = self.driver.clone() else {
            return;
        };
        self.active_database = db.clone();
        self.expanded_tables.clear();
        cx.notify();

        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let db_for_task = db.clone();
            let res = rt
                .spawn(async move {
                    drv.get_schema_tree(&db_for_task)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update(cx, |app, cx| {
                if app.active_database == db {
                    match res {
                        Ok(tree) => app.set_schema(Some(tree)),
                        Err(e) => app.global_error = Some(e),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn run_active_query(&mut self, cx: &mut Context<Self>) {
        self.sync_editor_to_active_tab(cx);
        let selected_range = self.editor_state.read(cx).selected_range();
        if self.driver.is_none() {
            return;
        }
        let Some(conn) = self.active_connection.clone() else {
            return;
        };
        let tab = &mut self.tabs[self.active_tab_idx];
        if tab.loading || tab.sql.trim().is_empty() {
            return;
        }

        let tab_id = tab.id.clone();
        let sql = extract_statement_at_cursor(&tab.sql, selected_range);
        let stmts = split_executable_statements(&sql);
        if stmts.is_empty() {
            return;
        }
        let is_multi = stmts.len() > 1;

        if conn.read_only && is_write_sql(&sql) {
            tab.error = Some(
                "Mode lecture seule (Read-Only) : cette requête d'écriture est bloquée sur cette connexion."
                    .to_string(),
            );
            cx.notify();
            return;
        }

        if matches!(conn.environment, EnvironmentTag::Prod | EnvironmentTag::Staging) {
            if let SqlRisk::Dangerous { reasons } = analyze_sql_risk(&sql) {
                self.pending_dangerous_query = Some(PendingDangerousQuery {
                    tab_id,
                    sql,
                    reasons,
                    env: conn.environment.clone(),
                    conn_name: conn.name.clone(),
                    run_as_script: is_multi,
                });
                cx.notify();
                return;
            }
        }

        self.persist_session();
        if is_multi {
            self.execute_script_now(tab_id, stmts, cx);
        } else {
            self.execute_query_now(tab_id, stmts[0].clone(), cx);
        }
    }

    fn run_active_script(&mut self, cx: &mut Context<Self>) {
        self.sync_editor_to_active_tab(cx);
        if self.driver.is_none() {
            return;
        }
        let Some(conn) = self.active_connection.clone() else {
            return;
        };
        let tab = &mut self.tabs[self.active_tab_idx];
        if tab.loading || tab.sql.trim().is_empty() {
            return;
        }

        let tab_id = tab.id.clone();
        let full_sql = tab.sql.clone();
        let stmts = split_executable_statements(&full_sql);
        if stmts.is_empty() {
            return;
        }

        if conn.read_only && is_write_sql(&full_sql) {
            tab.error = Some(
                "Mode lecture seule (Read-Only) : ce script contient des requêtes d'écriture bloquées."
                    .to_string(),
            );
            cx.notify();
            return;
        }

        if matches!(conn.environment, EnvironmentTag::Prod | EnvironmentTag::Staging) {
            if let SqlRisk::Dangerous { reasons } = analyze_sql_risk(&full_sql) {
                self.pending_dangerous_query = Some(PendingDangerousQuery {
                    tab_id,
                    sql: full_sql,
                    reasons,
                    env: conn.environment.clone(),
                    conn_name: conn.name.clone(),
                    run_as_script: true,
                });
                cx.notify();
                return;
            }
        }

        self.persist_session();
        if stmts.len() == 1 {
            self.execute_query_now(tab_id, stmts[0].clone(), cx);
        } else {
            self.execute_script_now(tab_id, stmts, cx);
        }
    }

    fn confirm_dangerous_query(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_dangerous_query.take() else {
            return;
        };
        if pending.run_as_script {
            let stmts = split_executable_statements(&pending.sql);
            if stmts.len() == 1 {
                self.execute_query_now(pending.tab_id, stmts[0].clone(), cx);
            } else if !stmts.is_empty() {
                self.execute_script_now(pending.tab_id, stmts, cx);
            }
        } else {
            self.execute_query_now(pending.tab_id, pending.sql, cx);
        }
    }

    fn execute_script_now(&mut self, tab_id: String, stmts: Vec<String>, cx: &mut Context<Self>) {
        let Some(drv) = self.driver.clone() else {
            return;
        };
        let Some(conn) = self.active_connection.clone() else {
            return;
        };
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.loading {
            return;
        }

        let query_id = Uuid::new_v4().to_string();
        let db = if self.active_database.is_empty() {
            None
        } else {
            Some(self.active_database.clone())
        };

        tab.loading = true;
        tab.error = None;
        tab.table_ctx = None;
        tab.edit_target = None;
        tab.pending_edits.clear();
        tab.active_query_id = Some(query_id.clone());
        self.editing_cell = None;
        self.pending_delete = None;
        cx.notify();

        let total = stmts.len();
        let has_ddl = stmts.iter().any(|s| {
            let u = s.trim_start().to_ascii_uppercase();
            u.starts_with("CREATE")
                || u.starts_with("DROP")
                || u.starts_with("ALTER")
                || u.starts_with("RENAME")
        });
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let outcome = rt
                .spawn(async move {
                    let overall_start = Instant::now();
                    let mut report_rows: Vec<Vec<CellValue>> = Vec::with_capacity(total);
                    let mut total_affected: u64 = 0;

                    for (idx, stmt) in stmts.into_iter().enumerate() {
                        let start = Instant::now();
                        let preview = preview_str(&stmt);
                        match drv.execute_query(&query_id, &stmt, 500).await {
                            Ok(r) => {
                                total_affected += r.rows_affected;
                                let _ = history::record_history(
                                    conn.id.clone(),
                                    conn.name.clone(),
                                    db.clone(),
                                    stmt,
                                    r.elapsed_ms,
                                    Some(r.rows.len()),
                                    None,
                                );
                                let count = if r.columns.is_empty() {
                                    r.rows_affected as i64
                                } else {
                                    r.rows.len() as i64
                                };
                                report_rows.push(vec![
                                    CellValue::Int((idx + 1) as i64),
                                    CellValue::Text(preview),
                                    CellValue::Int(count),
                                    CellValue::Int(r.elapsed_ms as i64),
                                    CellValue::Text("OK".into()),
                                ]);
                            }
                            Err(e) => {
                                let err_str = e.to_string();
                                let _ = history::record_history(
                                    conn.id.clone(),
                                    conn.name.clone(),
                                    db.clone(),
                                    stmt,
                                    start.elapsed().as_millis() as u64,
                                    None,
                                    Some(err_str.clone()),
                                );
                                return Err(format!(
                                    "Erreur sur l'instruction #{} / {} : {}",
                                    idx + 1,
                                    total,
                                    err_str
                                ));
                            }
                        }
                    }

                    Ok::<_, String>(QueryResult {
                        columns: vec![
                            ResultColumn { name: "#".into(), type_name: "INT".into() },
                            ResultColumn { name: "Requête".into(), type_name: "TEXT".into() },
                            ResultColumn { name: "Lignes".into(), type_name: "INT".into() },
                            ResultColumn { name: "Durée (ms)".into(), type_name: "INT".into() },
                            ResultColumn { name: "Statut".into(), type_name: "TEXT".into() },
                        ],
                        rows: report_rows,
                        rows_affected: total_affected,
                        elapsed_ms: overall_start.elapsed().as_millis() as u64,
                        truncated: false,
                    })
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update(cx, |app, cx| {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.loading = false;
                    t.active_query_id = None;
                    t.selected_cell = None;
                    match outcome {
                        Ok(r) => {
                            let ms = r.elapsed_ms;
                            t.result = Some(r);
                            t.error = None;
                            app.toast = Some(format!(
                                "Script exécuté : {total}/{total} requêtes ({ms} ms)"
                            ));
                            if has_ddl {
                                app.refresh_schema_and_databases(cx);
                            }
                        }
                        Err(e) => t.error = Some(e),
                    }
                }
                app.history_entries = history::list_history(100).unwrap_or_default();
                cx.notify();
            });
        })
        .detach();
    }

    fn execute_query_now(&mut self, tab_id: String, sql: String, cx: &mut Context<Self>) {
        let Some(drv) = self.driver.clone() else {
            return;
        };
        let Some(conn) = self.active_connection.clone() else {
            return;
        };
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.loading {
            return;
        }

        let query_id = Uuid::new_v4().to_string();
        let db = if self.active_database.is_empty() {
            None
        } else {
            Some(self.active_database.clone())
        };

        tab.loading = true;
        tab.error = None;
        tab.table_ctx = None;
        tab.edit_target = None;
        tab.pending_edits.clear();
        tab.active_query_id = Some(query_id.clone());
        self.editing_cell = None;
        self.pending_delete = None;
        cx.notify();

        let sql_for_detect = sql.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let outcome = rt
                .spawn(async move {
                    let start = Instant::now();
                    match drv.execute_query(&query_id, &sql, 500).await {
                        Ok(r) => {
                            let _ = history::record_history(
                                conn.id,
                                conn.name,
                                db,
                                sql,
                                r.elapsed_ms,
                                Some(r.rows.len()),
                                None,
                            );
                            Ok(r)
                        }
                        Err(e) => {
                            let err_str = e.to_string();
                            let _ = history::record_history(
                                conn.id,
                                conn.name,
                                db,
                                sql,
                                start.elapsed().as_millis() as u64,
                                None,
                                Some(err_str.clone()),
                            );
                            Err(err_str)
                        }
                    }
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update(cx, |app, cx| {
                let detected = outcome.as_ref().ok().and_then(|res| {
                    detect_editable_table(
                        &sql_for_detect,
                        &app.active_database,
                        app.schema.as_ref(),
                        res,
                    )
                });
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.loading = false;
                    t.active_query_id = None;
                    t.selected_cell = None;
                    match outcome {
                        Ok(r) => {
                            t.edit_target = detected;
                            t.result = Some(r);
                            t.error = None;
                            let upper = sql_for_detect.trim_start().to_ascii_uppercase();
                            if upper.starts_with("CREATE")
                                || upper.starts_with("DROP")
                                || upper.starts_with("ALTER")
                                || upper.starts_with("RENAME")
                            {
                                app.refresh_schema_and_databases(cx);
                            }
                        }
                        Err(e) => t.error = Some(e),
                    }
                }
                app.history_entries = history::list_history(100).unwrap_or_default();
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_active_query(&mut self) {
        let Some(drv) = self.driver.clone() else {
            return;
        };
        let Some(qid) = self.tabs[self.active_tab_idx].active_query_id.clone() else {
            return;
        };
        self.rt.spawn(async move {
            let _ = drv.cancel_query(&qid).await;
        });
    }

    fn load_table_page(
        &mut self,
        tab_idx: usize,
        database: String,
        table: String,
        page: usize,
        page_size: usize,
        order_col: Option<String>,
        order_asc: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drv) = self.driver.clone() else {
            return;
        };
        let tab = &mut self.tabs[tab_idx];
        let tab_id = tab.id.clone();
        tab.loading = true;
        tab.error = None;

        let engine = self
            .active_connection
            .as_ref()
            .map(|c| c.engine)
            .unwrap_or(DbEngine::MariaDb);
        let sql = format_select_preview(engine, &database, &table, page_size, page * page_size, order_col.as_deref(), order_asc);
        tab.sql = sql.clone();
        if tab_idx == self.active_tab_idx {
            self.load_active_tab_into_editor(window, cx);
        }
        cx.notify();

        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let db_c = database.clone();
            let tbl_c = table.clone();
            let oc_c = order_col.clone();
            let res: Result<TablePageResult, String> = rt
                .spawn(async move {
                    drv.fetch_table_page(
                        &db_c,
                        &tbl_c,
                        page_size,
                        page * page_size,
                        oc_c.map(|c| (c, order_asc)),
                    )
                    .await
                    .map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

            let _ = this.update(cx, |app, cx| {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.loading = false;
                    t.selected_cell = None;
                    match res {
                        Ok(page_res) => {
                            let pks = page_res.primary_keys;
                            t.edit_target = if pks.is_empty() {
                                None
                            } else {
                                Some(EditTarget {
                                    database: database.clone(),
                                    table: table.clone(),
                                    primary_keys: pks.clone(),
                                })
                            };
                            t.table_ctx = Some(TableContext {
                                database,
                                table,
                                primary_keys: pks,
                                total_rows: page_res.total_rows,
                                page,
                                page_size,
                                order_col,
                                order_asc,
                            });
                            t.pending_edits.clear();
                            t.result = Some(page_res.result);
                            t.error = None;
                        }
                        Err(e) => t.error = Some(e),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = &self.tabs[self.active_tab_idx];
        let is_loading = active_tab.loading;
        let is_connected = self.active_connection.is_some();

        div()
            .h(px(44.))
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(BG_HEADER))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(SKY))
                            .child("QueryDeck GPUI"),
                    )
                    .children(self.active_connection.as_ref().zip(self.server_info.as_ref()).map(
                        |(conn, info)| {
                            let (env_lbl, env_col) = env_badge(&conn.environment);
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(BG_HOVER))
                                        .text_xs()
                                        .text_color(rgb(env_col))
                                        .child(env_lbl),
                                )
                                .when(conn.read_only, |el| {
                                    el.child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(rgba(0xf59e0b26))
                                            .border_1()
                                            .border_color(rgb(AMBER))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(AMBER))
                                            .child("🔒 LECTURE SEULE"),
                                    )
                                })
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(TEXT_MAIN))
                                        .child(conn.name.clone()),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgba(0x10b98126))
                                        .text_xs()
                                        .text_color(rgb(EMERALD))
                                        .child(format!(
                                            "{} {}",
                                            info.engine.display_name(),
                                            info.version
                                        )),
                                )
                        },
                    ))
                    .when(!is_connected && self.connecting_name.is_none(), |el| {
                        el.child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(BG_HOVER))
                                .text_xs()
                                .text_color(rgb(TEXT_SUB))
                                .child("Déconnecté"),
                        )
                    })
                    .children(self.connecting_name.as_ref().map(|name| {
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgba(0xf59e0b2a))
                            .border_1()
                            .border_color(rgb(AMBER))
                            .text_xs()
                            .text_color(rgb(AMBER))
                            .child(format!("⏳ Connexion à {name}…"))
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(is_connected && is_loading, |el| {
                        el.child(
                            Button::new("btn-stop")
                                .danger()
                                .small()
                                .label("■ Stop (KILL QUERY)")
                                .on_click(cx.listener(|this, _, _, _| {
                                    this.cancel_active_query();
                                })),
                        )
                    })
                    .when(is_connected && !is_loading, |el| {
                        el.child(
                            Button::new("btn-format-sql")
                                .small()
                                .label("Formater")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.format_active_sql(window, cx);
                                })),
                        )
                        .child(
                            Button::new("btn-run-script")
                                .small()
                                .label("▶▶ Script")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_active_script(cx);
                                })),
                        )
                        .child(
                            Button::new("btn-run")
                                .primary()
                                .small()
                                .label("▶ Exécuter (Ctrl+Enter)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_active_query(cx);
                                })),
                        )
                    })
                    .when(!is_connected, |el| {
                        el.child(
                            Button::new("btn-new-conn-top")
                                .primary()
                                .small()
                                .label("+ Nouvelle connexion")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.conn_modal = Some(ConnModalState::new_empty(window, cx));
                                    cx.notify();
                                })),
                        )
                    })
                    .when(is_connected, |el| {
                        el.child(
                            Button::new("btn-reconnect")
                                .small()
                                .label("↻ Reconnecter")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(conn) = this.active_connection.clone() {
                                        this.connect_saved(conn, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("btn-disconnect")
                                .small()
                                .label("Déconnecter")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.disconnect(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("btn-snippets")
                            .small()
                            .label("★ Favoris")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_snippets = !this.show_snippets;
                                if this.show_snippets {
                                    this.show_history = false;
                                    this.snippets = snippets::list_snippets().unwrap_or_default();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-history")
                            .small()
                            .label("Historique")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_history = !this.show_history;
                                if this.show_history {
                                    this.show_snippets = false;
                                    this.history_entries =
                                        history::list_history(100).unwrap_or_default();
                                }
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_connection_item(
        &self,
        i: usize,
        conn: &ConnectionConfig,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_active = self
            .active_connection
            .as_ref()
            .map(|a| a.id == conn.id)
            .unwrap_or(false);
        let is_connecting = self.connecting_id.as_deref() == Some(conn.id.as_str());
        let has_ssh = conn
            .ssh_tunnel
            .as_ref()
            .map(|s| s.enabled)
            .unwrap_or(false);
        let conn_connect = conn.clone();
        let conn_edit = conn.clone();
        let conn_del_id = conn.id.clone();

        div()
            .id(("conn", i))
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .bg(if is_connecting {
                rgba(0xf59e0b22)
            } else if is_active {
                rgba(0x0ea5e922)
            } else {
                rgba(0x00000000)
            })
            .border_1()
            .border_color(if is_connecting {
                rgb(AMBER)
            } else if is_active {
                rgb(SKY)
            } else {
                rgb(BG_PANEL)
            })
            .hover(|s| s.bg(rgb(BG_HOVER)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.connect_saved(conn_connect.clone(), cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(rgb(if is_connecting {
                                        AMBER
                                    } else if is_active {
                                        EMERALD
                                    } else {
                                        TEXT_MUTED
                                    })),
                            )
                            .child(
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(rgb(BG_HOVER))
                                    .text_xs()
                                    .text_color(rgb(TEXT_SUB))
                                    .child(conn.engine.short_tag()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(TEXT_MAIN))
                                    .child(conn.name.clone()),
                            )
                            .when(is_connecting, |el| {
                                el.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(rgba(0xf59e0b2a))
                                        .text_xs()
                                        .text_color(rgb(AMBER))
                                        .child("…"),
                                )
                            })
                            .when(conn.read_only, |el| {
                                el.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(rgba(0xf59e0b2a))
                                        .text_xs()
                                        .text_color(rgb(AMBER))
                                        .child("RO"),
                                )
                            })
                            .when(has_ssh, |el| {
                                el.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(rgba(0x38bdf822))
                                        .text_xs()
                                        .text_color(rgb(SKY))
                                        .child("SSH"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id(("conn-edit", i))
                                    .px_1()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .hover(|s| s.text_color(rgb(TEXT_MAIN)))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.conn_modal =
                                            Some(ConnModalState::from_config(&conn_edit, window, cx));
                                        cx.notify();
                                    }))
                                    .child("✎"),
                            )
                            .child(
                                div()
                                    .id(("conn-del", i))
                                    .px_1()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .hover(|s| s.text_color(rgb(RED)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.delete_saved_connection(conn_del_id.clone(), cx);
                                    }))
                                    .child("✕"),
                            ),
                    ),
            )
            .child(
                div()
                    .pl_4()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child(if conn.engine == DbEngine::Sqlite {
                        conn.database
                            .clone()
                            .unwrap_or_else(|| conn.host.clone())
                    } else {
                        format!("{}@{}:{}", conn.username, conn.host, conn.port)
                    }),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let filter_q = self.table_filter_state.read(cx).value().trim().to_lowercase();

        let mut ungrouped: Vec<(usize, &ConnectionConfig)> = Vec::new();
        let mut grouped: BTreeMap<String, Vec<(usize, &ConnectionConfig)>> = BTreeMap::new();
        for (i, conn) in self.saved_connections.iter().enumerate() {
            match conn.group.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
                Some(g) => grouped.entry(g.to_string()).or_default().push((i, conn)),
                None => ungrouped.push((i, conn)),
            }
        }

        div()
            .w(px(280.))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(BG_PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            // Saved Connections
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap_1()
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
                                    .child(format!("CONNEXIONS ({})", self.saved_connections.len())),
                            )
                            .child(
                                Button::new("btn-add-conn")
                                    .small()
                                    .label("+ Ajouter")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.conn_modal =
                                            Some(ConnModalState::new_empty(window, cx));
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("conns-scroll")
                            .max_h(px(230.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_1()
                            // Ungrouped connections first
                            .children(
                                ungrouped
                                    .into_iter()
                                    .map(|(i, conn)| self.render_connection_item(i, conn, cx)),
                            )
                            // Collapsible connection groups (alphabetical)
                            .children(grouped.into_iter().enumerate().map(
                                |(g_idx, (group_name, conns))| {
                                    let is_collapsed = self.collapsed_groups.contains(&group_name);
                                    let toggle_name = group_name.clone();
                                    let count = conns.len();
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .id(("grp", g_idx))
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .hover(|s| s.bg(rgb(BG_HOVER)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if !this.collapsed_groups.remove(&toggle_name) {
                                                        this.collapsed_groups
                                                            .insert(toggle_name.clone());
                                                    }
                                                    cx.notify();
                                                }))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(TEXT_SUB))
                                                        .child(if is_collapsed { "▸" } else { "▾" })
                                                        .child(group_name),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_MUTED))
                                                        .child(format!("{count}")),
                                                ),
                                        )
                                        .when(!is_collapsed, |el| {
                                            el.child(
                                                div()
                                                    .ml_2()
                                                    .pl_1p5()
                                                    .border_l_1()
                                                    .border_color(rgb(BORDER))
                                                    .flex()
                                                    .flex_col()
                                                    .gap_0p5()
                                                    .children(conns.into_iter().map(|(i, conn)| {
                                                        self.render_connection_item(i, conn, cx)
                                                    })),
                                            )
                                        })
                                },
                            )),
                    ),
            )
            // Databases
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_MUTED))
                            .child(format!("BASES ({})", self.databases.len())),
                    )
                    .child(
                        div()
                            .id("dbs-scroll")
                            .max_h(px(96.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(self.databases.iter().enumerate().map(|(i, db)| {
                                let selected = db.name == self.active_database;
                                let db_name = db.name.clone();
                                div()
                                    .id(("db", i))
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .text_xs()
                                    .bg(if selected { rgb(SKY) } else { rgb(BG_HOVER) })
                                    .text_color(rgb(if selected { BG_APP } else { TEXT_SUB }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_database(db_name.clone(), cx);
                                    }))
                                    .child(db.name.clone())
                            })),
                    ),
            )
            // Collapsible Tables + Filter
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_2()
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
                                    .child(match &self.schema {
                                        Some(s) => format!("TABLES ({})", s.tables.len()),
                                        None => "TABLES".into(),
                                    }),
                            )
                            .when(self.driver.is_some(), |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .when(self.schema.is_some(), |el| {
                                            el.child(
                                                Button::new("btn-dump-db")
                                                    .small()
                                                    .label("Dump")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.open_dump_modal(cx);
                                                    })),
                                            )
                                        })
                                        .child(
                                            Button::new("btn-refresh-schema")
                                                .small()
                                                .label("↻")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.refresh_schema_and_databases(cx);
                                                })),
                                        ),
                                )
                            }),
                    )
                    .child(Input::new(&self.table_filter_state).small())
                    .child(
                        div()
                            .id("tables-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .children(self.schema.iter().flat_map(|s| s.tables.iter()).enumerate().filter_map(
                                |(idx, table)| {
                                    if !filter_q.is_empty()
                                        && !table.name.to_lowercase().contains(&filter_q)
                                    {
                                        return None;
                                    }
                                    let is_expanded = self.expanded_tables.contains(&table.name);
                                    let name_for_toggle = table.name.clone();
                                    let name_for_open = table.name.clone();
                                    let rows_hint = table
                                        .estimated_rows
                                        .map(|r| format!("~{r}"))
                                        .unwrap_or_default();

                                    Some(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .rounded_sm()
                                                    .hover(|s| s.bg(rgb(BG_HOVER)))
                                                    .child(
                                                        div()
                                                            .id(("exp", idx))
                                                            .w(px(20.))
                                                            .h(px(24.))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .text_xs()
                                                            .text_color(rgb(TEXT_MUTED))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if !this
                                                                        .expanded_tables
                                                                        .remove(&name_for_toggle)
                                                                    {
                                                                        this.expanded_tables.insert(
                                                                            name_for_toggle.clone(),
                                                                        );
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            ))
                                                            .child(if is_expanded {
                                                                "▾"
                                                            } else {
                                                                "▸"
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(("tbl", idx))
                                                            .flex_1()
                                                            .py_1()
                                                            .pr_2()
                                                            .cursor_pointer()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    let db =
                                                                        this.active_database.clone();
                                                                    let sql = format!(
                                                                        "SELECT * FROM `{db}`.`{name_for_open}` LIMIT 100;"
                                                                    );
                                                                    let tab_idx = this.add_tab(
                                                                        Some(name_for_open.clone()),
                                                                        sql,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                    this.load_table_page(
                                                                        tab_idx,
                                                                        db,
                                                                        name_for_open.clone(),
                                                                        0,
                                                                        100,
                                                                        None,
                                                                        true,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(rgb(TEXT_MAIN))
                                                                    .child(table.name.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(rgb(TEXT_MUTED))
                                                                    .child(rows_hint),
                                                            ),
                                                    ),
                                            )
                                            .when(is_expanded, |el| {
                                                el.child(
                                                    div()
                                                        .ml_4()
                                                        .pl_2()
                                                        .border_l_1()
                                                        .border_color(rgb(BORDER))
                                                        .flex()
                                                        .flex_col()
                                                        .children(table.columns.iter().map(|col| {
                                                            div()
                                                                .py_0p5()
                                                                .flex()
                                                                .justify_between()
                                                                .text_xs()
                                                                .child(
                                                                    div()
                                                                        .text_color(rgb(
                                                                            if col.is_primary_key {
                                                                                AMBER
                                                                            } else {
                                                                                TEXT_SUB
                                                                            },
                                                                        ))
                                                                        .child(col.name.clone()),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_color(rgb(TEXT_MUTED))
                                                                        .child(
                                                                            col.data_type.clone(),
                                                                        ),
                                                                )
                                                        })),
                                                )
                                            }),
                                    )
                                },
                            )),
                    ),
            )
    }

    fn render_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = &self.tabs[self.active_tab_idx];

        if let Some(err) = &tab.error {
            let err_copy = err.clone();
            return div()
                .flex_1()
                .p_4()
                .child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(rgba(0x7f1d1d44))
                        .border_1()
                        .border_color(rgb(RED))
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(RED))
                                .child(err.clone()),
                        )
                        .child(
                            Button::new("btn-copy-res-err")
                                .small()
                                .label("Copier")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        err_copy.clone(),
                                    ));
                                    this.toast = Some("Erreur copiée".into());
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element();
        }

        if tab.loading && tab.result.is_none() {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(SKY))
                .child("Chargement des résultats…")
                .into_any_element();
        }

        let Some(result) = &tab.result else {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(TEXT_MUTED))
                .child("Écris une requête SQL puis clique sur ▶ Exécuter.")
                .into_any_element();
        };

        if result.columns.is_empty() {
            return div()
                .flex_1()
                .p_4()
                .text_xs()
                .text_color(rgb(EMERALD))
                .child(format!(
                    "Requête exécutée avec succès — {} ligne(s) affectée(s) ({} ms).",
                    result.rows_affected, result.elapsed_ms
                ))
                .into_any_element();
        }

        let tctx = tab.table_ctx.clone();
        let can_edit = self.can_edit_active_tab();
        let pending_count = tab.pending_edits.len();
        let filter_q = self.result_filter_state.read(cx).value().trim().to_lowercase();
        let visible_indices: Vec<usize> = if filter_q.is_empty() {
            (0..result.rows.len()).collect()
        } else {
            result
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| {
                    row.iter()
                        .any(|c| format_cell(c).to_lowercase().contains(&filter_q))
                })
                .map(|(i, _)| i)
                .collect()
        };
        let visible_count = visible_indices.len();
        let col_widths: Vec<f32> = result
            .columns
            .iter()
            .map(|c| smart_col_width(&c.name, &c.type_name))
            .collect();
        let total_grid_width: f32 = 44.0 + col_widths.iter().sum::<f32>();

        // Selected cell inspector text
        let inspector = tab.selected_cell.and_then(|(r, c)| {
            let col_name = result.columns.get(c)?.name.clone();
            let raw = if let Some(edit) = tab.pending_edits.get(&(r, c)) {
                edit.new_value.clone().unwrap_or_else(|| "NULL".into())
            } else {
                format_cell(result.rows.get(r)?.get(c)?)
            };
            let pretty = try_pretty_json(&raw).unwrap_or(raw);
            Some((r, c, col_name, pretty))
        });

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            // Results toolbar
            .child(
                div()
                    .px_3()
                    .py_1()
                    .bg(rgb(BG_PANEL))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(TEXT_SUB))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("btn-toggle-editor")
                                    .small()
                                    .label(if self.show_editor {
                                        "Éditeur ▾"
                                    } else {
                                        "Éditeur ▸"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_editor = !this.show_editor;
                                        cx.notify();
                                    })),
                            )
                            .child(format!(
                                "{}{} ligne(s){} · {} ms",
                                visible_count,
                                if !filter_q.is_empty() {
                                    format!(" / {}", result.rows.len())
                                } else {
                                    String::new()
                                },
                                tctx.as_ref()
                                    .and_then(|tc| tc.total_rows)
                                    .map(|t| format!(" (total : {t})"))
                                    .unwrap_or_default(),
                                result.elapsed_ms
                            ))
                            .child(div().w(px(160.)).child(Input::new(&self.result_filter_state).small()))
                            .when(can_edit, |el| {
                                el.child(
                                    Button::new("btn-insert-row")
                                        .small()
                                        .label("+ Ligne")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_insert_row_modal(window, cx);
                                        })),
                                )
                            })
                            .when(can_edit && tab.selected_cell.is_some(), |el| {
                                el.child(
                                    Button::new("btn-delete-row")
                                        .danger()
                                        .small()
                                        .label("Supprimer")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.prepare_delete_selected_row(cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(pending_count > 0, |el| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgba(0xf59e0b2a))
                                        .text_xs()
                                        .text_color(rgb(AMBER))
                                        .child(format!("{pending_count} modif(s)")),
                                )
                                .child(
                                    Button::new("btn-preview-sql")
                                        .small()
                                        .label(if self.show_pending_sql {
                                            "Masquer SQL"
                                        } else {
                                            "Voir SQL"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_pending_sql = !this.show_pending_sql;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("btn-commit-edits")
                                        .primary()
                                        .small()
                                        .disabled(self.committing_edits)
                                        .label(if self.committing_edits {
                                            "Commit…"
                                        } else {
                                            "Appliquer"
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.commit_pending_edits(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("btn-discard-edits")
                                        .small()
                                        .disabled(self.committing_edits)
                                        .label("Annuler")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.editing_cell = None;
                                            this.show_pending_sql = false;
                                            this.tabs[this.active_tab_idx].pending_edits.clear();
                                            cx.notify();
                                        })),
                                )
                            })
                            .children(tctx.clone().map(|tc| {
                                let total_pages = tc
                                    .total_rows
                                    .map(|t| (t as usize).div_ceil(tc.page_size).max(1));
                                let can_prev = tc.page > 0;
                                let can_next = match total_pages {
                                    Some(tp) => tc.page + 1 < tp,
                                    None => result.rows.len() >= tc.page_size,
                                };
                                let tc_prev = tc.clone();
                                let tc_next = tc.clone();

                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("pg-prev")
                                            .small()
                                            .disabled(!can_prev)
                                            .label("◀")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.load_table_page(
                                                    this.active_tab_idx,
                                                    tc_prev.database.clone(),
                                                    tc_prev.table.clone(),
                                                    tc_prev.page.saturating_sub(1),
                                                    tc_prev.page_size,
                                                    tc_prev.order_col.clone(),
                                                    tc_prev.order_asc,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(div().px_1().child(match total_pages {
                                        Some(tp) => format!("{} / {tp}", tc.page + 1),
                                        None => format!("Page {}", tc.page + 1),
                                    }))
                                    .child(
                                        Button::new("pg-next")
                                            .small()
                                            .disabled(!can_next)
                                            .label("▶")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.load_table_page(
                                                    this.active_tab_idx,
                                                    tc_next.database.clone(),
                                                    tc_next.table.clone(),
                                                    tc_next.page + 1,
                                                    tc_next.page_size,
                                                    tc_next.order_col.clone(),
                                                    tc_next.order_asc,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                            }))
                            .child(
                                Button::new("btn-export-csv")
                                    .small()
                                    .label("CSV")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.export_results_to_file("csv", cx);
                                    })),
                            )
                            .child(
                                Button::new("btn-export-json")
                                    .small()
                                    .label("JSON")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.export_results_to_file("json", cx);
                                    })),
                            )
                            .child(
                                Button::new("btn-export-sql")
                                    .small()
                                    .label("SQL")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.export_results_to_file("sql", cx);
                                    })),
                            ),
                    ),
            )
            // Pending SQL preview bar (when "Voir SQL" is toggled)
            .when(self.show_pending_sql && pending_count > 0, |el| {
                let preview_lines: Vec<String> = tab
                    .edit_target
                    .as_ref()
                    .map(|et| {
                        tab.pending_edits
                            .values()
                            .map(|e| {
                                format_update_sql(&CellUpdateRequest {
                                    database: et.database.clone(),
                                    table: et.table.clone(),
                                    primary_keys: e.primary_keys.clone(),
                                    column: e.column.clone(),
                                    new_value: e.new_value.clone(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                el.child(
                    div()
                        .id("pending-sql-preview")
                        .max_h(px(120.))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .bg(rgba(0xf59e0b14))
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(preview_lines.into_iter().map(|line| {
                            div().text_xs().text_color(rgb(AMBER)).child(line)
                        })),
                )
            })
            // Pending DELETE confirmation bar
            .children(self.pending_delete.as_ref().map(|del_req| {
                let sql_preview = format_delete_sql(del_req);
                div()
                    .px_3()
                    .py_2()
                    .bg(rgba(0x7f1d1d55))
                    .border_b_1()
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
                            .child(sql_preview),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new("btn-confirm-delete")
                                    .danger()
                                    .small()
                                    .label("Confirmer DELETE")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_delete_row(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("btn-cancel-delete")
                                    .small()
                                    .label("Annuler")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending_delete = None;
                                        cx.notify();
                                    })),
                            ),
                    )
            }))
            // 2D Grid: sticky horizontal-scrolled header + GPU-virtualized vertical uniform_list
            // Normal mouse wheel = vertical; Shift+wheel / trackpad X / bottom scrollbar = horizontal.
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                        let px_delta = ev.delta.pixel_delta(px(28.));
                        let dx = if ev.modifiers.shift && !px_delta.y.is_zero() {
                            px_delta.y
                        } else if !px_delta.x.is_zero() {
                            px_delta.x
                        } else {
                            return;
                        };
                        let cur = this.grid_h_scroll.offset();
                        let max_x = this.grid_h_scroll.max_offset().x;
                        let next_x = (cur.x + dx).clamp(-max_x, px(0.));
                        this.grid_h_scroll.set_offset(point(next_x, cur.y));
                        cx.notify();
                    }))
                    // Sticky Header Row (owns the horizontal ScrollHandle for exact max_offset)
                    .child(
                        div()
                            .id("grid-header-x")
                            .h(px(34.))
                            .w_full()
                            .flex_shrink_0()
                            .overflow_x_scroll()
                            .track_scroll(&self.grid_h_scroll)
                            .bg(rgb(BG_HEADER))
                            .border_b_1()
                            .border_color(rgb(BORDER))
                            .child(
                                div()
                                    .w(px(total_grid_width))
                                    .min_w_full()
                                    .h_full()
                                    .flex()
                                    .child(
                                        div()
                                            .w(px(44.))
                                            .h_full()
                                            .flex_shrink_0()
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .border_r_1()
                                            .border_color(rgb(BORDER))
                                            .text_xs()
                                            .text_color(rgb(TEXT_MUTED))
                                            .child("#"),
                                    )
                                    .children(result.columns.iter().enumerate().map(|(c_idx, col)| {
                                        let col_w = col_widths[c_idx];
                                        let is_pk = tab
                                            .edit_target
                                            .as_ref()
                                            .map(|et| et.primary_keys.contains(&col.name))
                                            .unwrap_or(false);
                                        let is_sorted = tctx
                                            .as_ref()
                                            .and_then(|tc| tc.order_col.as_deref())
                                            == Some(col.name.as_str());
                                        let sort_arrow = if is_sorted {
                                            if tctx.as_ref().map(|tc| tc.order_asc).unwrap_or(true) {
                                                " ▲"
                                            } else {
                                                " ▼"
                                            }
                                        } else {
                                            ""
                                        };
                                        let col_name = col.name.clone();
                                        let tc_opt = tctx.clone();
                                        div()
                                            .id(("col-hdr", c_idx))
                                            .w(px(col_w))
                                            .h_full()
                                            .flex_shrink_0()
                                            .overflow_hidden()
                                            .px_2()
                                            .flex()
                                            .flex_col()
                                            .justify_center()
                                            .border_r_1()
                                            .border_color(rgb(BORDER))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(rgb(BG_HOVER)))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if let Some(tc) = &tc_opt {
                                                    let asc = if tc.order_col.as_deref()
                                                        == Some(col_name.as_str())
                                                    {
                                                        !tc.order_asc
                                                    } else {
                                                        true
                                                    };
                                                    this.load_table_page(
                                                        this.active_tab_idx,
                                                        tc.database.clone(),
                                                        tc.table.clone(),
                                                        0,
                                                        tc.page_size,
                                                        Some(col_name.clone()),
                                                        asc,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            }))
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(if is_pk {
                                                        AMBER
                                                    } else {
                                                        TEXT_MAIN
                                                    }))
                                                    .child(format!(
                                                        "{}{}{}",
                                                        if is_pk { "* " } else { "" },
                                                        col.name,
                                                        sort_arrow
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .text_xs()
                                                    .text_color(rgb(TEXT_MUTED))
                                                    .child(col.type_name.clone()),
                                            )
                                    })),
                            ),
                    )
                    // Virtualized Vertical Data Rows (normal wheel ALWAYS scrolls vertically)
                    .child(
                        uniform_list(
                            "grid-rows",
                            visible_count,
                            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                                let tab = &this.tabs[this.active_tab_idx];
                                let Some(res) = &tab.result else {
                                    return Vec::new();
                                };
                                let h_offset_x = this.grid_h_scroll.offset().x;
                                let offset = tab
                                    .table_ctx
                                    .as_ref()
                                    .map(|tc| tc.page * tc.page_size)
                                    .unwrap_or(0);
                                let mut items = Vec::with_capacity(range.len());

                                for vis_idx in range {
                                    let Some(&r_idx) = visible_indices.get(vis_idx) else {
                                        continue;
                                    };
                                    let Some(row) = res.rows.get(r_idx) else {
                                        continue;
                                    };
                                    let row_bg = if vis_idx % 2 == 1 {
                                        BG_ROW_ALT
                                    } else {
                                        BG_APP
                                    };

                                    let el = div()
                                        .h(px(26.))
                                        .w_full()
                                        .overflow_hidden()
                                        .bg(rgb(row_bg))
                                        .border_b_1()
                                        .border_color(rgb(0x18181b))
                                        .hover(|s| s.bg(rgb(0x1c1c22)))
                                        .child(
                                            div()
                                                .ml(h_offset_x)
                                                .w(px(total_grid_width))
                                                .min_w_full()
                                                .h_full()
                                                .flex()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .w(px(44.))
                                                        .h_full()
                                                        .flex_shrink_0()
                                                        .px_2()
                                                        .flex()
                                                        .items_center()
                                                        .border_r_1()
                                                        .border_color(rgb(0x1f1f23))
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_MUTED))
                                                        .child((offset + r_idx + 1).to_string()),
                                                )
                                                .children(row.iter().enumerate().map(
                                                    |(c_idx, cell)| {
                                                        let col_w = col_widths
                                                            .get(c_idx)
                                                            .copied()
                                                            .unwrap_or(140.0);
                                                        let pending =
                                                            tab.pending_edits.get(&(r_idx, c_idx));
                                                        let is_dirty = pending.is_some();
                                                        let (is_null, preview) = match pending {
                                                            Some(edit) => match &edit.new_value {
                                                                Some(s) => (false, preview_str(s)),
                                                                None => (true, "NULL".into()),
                                                            },
                                                            None => (
                                                                matches!(cell, CellValue::Null),
                                                                format_cell_preview(cell),
                                                            ),
                                                        };
                                                        let selected =
                                                            tab.selected_cell == Some((r_idx, c_idx));
                                                        let is_editing =
                                                            this.editing_cell == Some((r_idx, c_idx));
                                                        div()
                                                            .id(("cell", r_idx * 1000 + c_idx))
                                                            .w(px(col_w))
                                                            .h_full()
                                                            .flex_shrink_0()
                                                            .px_2()
                                                            .flex()
                                                            .items_center()
                                                            .overflow_hidden()
                                                            .border_r_1()
                                                            .border_color(rgb(0x1f1f23))
                                                            .cursor_pointer()
                                                            .bg(if is_dirty {
                                                                rgba(0xf59e0b2a)
                                                            } else if selected {
                                                                rgba(0x0ea5e928)
                                                            } else {
                                                                rgba(0x00000000)
                                                            })
                                                            .on_click(cx.listener(
                                                                move |this,
                                                                      ev: &ClickEvent,
                                                                      window,
                                                                      cx| {
                                                                    if this.editing_cell
                                                                        == Some((r_idx, c_idx))
                                                                    {
                                                                        return;
                                                                    }
                                                                    this.tabs[this.active_tab_idx]
                                                                        .selected_cell =
                                                                        Some((r_idx, c_idx));
                                                                    if ev.click_count() >= 2 {
                                                                        this.start_inline_edit(
                                                                            r_idx, c_idx, window,
                                                                            cx,
                                                                        );
                                                                    } else {
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            ))
                                                            .when(is_editing, |el| {
                                                                el.px_0p5().child(
                                                                    Input::new(&this.inline_input)
                                                                        .small()
                                                                        .w_full(),
                                                                )
                                                            })
                                                            .when(!is_editing, |el| {
                                                                el.child(
                                                                    div()
                                                                        .w_full()
                                                                        .whitespace_nowrap()
                                                                        .overflow_hidden()
                                                                        .text_ellipsis()
                                                                        .text_xs()
                                                                        .text_color(rgb(
                                                                            if is_dirty {
                                                                                AMBER
                                                                            } else if is_null {
                                                                                TEXT_MUTED
                                                                            } else {
                                                                                TEXT_MAIN
                                                                            },
                                                                        ))
                                                                        .child(preview),
                                                                )
                                                            })
                                                    },
                                                )),
                                        );
                                    items.push(el);
                                }
                                items
                            }),
                        )
                        .track_scroll(&self.grid_v_scroll)
                        .flex_1()
                        .min_h_0()
                        .w_full(),
                    )
                    // Visible vertical & horizontal scrollbars
                    .child(Scrollbar::vertical(&self.grid_v_scroll))
                    .child(Scrollbar::horizontal(&self.grid_h_scroll)),
            )
            // Cell Inspector
            .children(inspector.map(|(r_idx, c_idx, col_name, pretty)| {
                let copy_val = pretty.clone();
                div()
                    .h(px(120.))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(BG_PANEL))
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(SKY))
                                    .child(format!("Inspecteur : {col_name}")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .when(can_edit, |el| {
                                        el.child(
                                            Button::new("btn-edit-cell")
                                                .small()
                                                .label("Éditer")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.start_inline_edit(
                                                            r_idx, c_idx, window, cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new("btn-null-cell")
                                                .small()
                                                .label("Mettre NULL")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.editing_cell = None;
                                                    this.stage_cell_edit(r_idx, c_idx, None, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new("btn-copy-cell")
                                            .small()
                                            .label("Copier")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_val.clone(),
                                                ));
                                                this.toast = Some("Cellule copiée !".into());
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("btn-close-insp")
                                            .small()
                                            .label("✕")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.tabs[this.active_tab_idx].selected_cell = None;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("insp-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .text_xs()
                            .text_color(rgb(TEXT_MAIN))
                            .child(pretty),
                    )
            }))
            .into_any_element()
    }

    fn render_history(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(340.))
            .h_full()
            .bg(rgb(BG_PANEL))
            .border_l_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_MAIN))
                            .child(format!("Historique ({})", self.history_entries.len())),
                    )
                    .child(
                        Button::new("btn-clear-hist")
                            .small()
                            .label("Vider")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let _ = history::clear_history();
                                this.history_entries.clear();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("hist-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(self.history_entries.iter().enumerate().map(|(i, entry)| {
                        let sql_load = entry.sql.clone();
                        div()
                            .id(("hist", i))
                            .p_2()
                            .rounded_md()
                            .bg(rgb(BG_APP))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .cursor_pointer()
                            .hover(|s| s.border_color(rgb(SKY)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.tabs[this.active_tab_idx].sql = sql_load.clone();
                                this.load_active_tab_into_editor(window, cx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child(entry.connection_name.clone())
                                    .child(if entry.error.is_some() {
                                        "Erreur".to_string()
                                    } else {
                                        format!(
                                            "{} ligne(s) · {} ms",
                                            entry.row_count.unwrap_or(0),
                                            entry.elapsed_ms
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .mt_1()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MAIN))
                                    .child(entry.sql.clone()),
                            )
                    })),
            )
    }

    fn render_snippets(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(300.))
            .h_full()
            .bg(rgb(BG_PANEL))
            .border_l_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_SUB))
                            .child(format!("FAVORIS / SNIPPETS ({})", self.snippets.len())),
                    )
                    .child(
                        Button::new("btn-close-snippets")
                            .small()
                            .label("✕")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_snippets = false;
                                cx.notify();
                            })),
                    ),
            )
            // Quick save current tab as snippet
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(Input::new(&self.snippet_title_input).small())
                    .child(
                        Button::new("btn-save-snippet")
                            .primary()
                            .small()
                            .label("★ Enregistrer l'onglet actif")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_current_tab_as_snippet(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("snippets-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .when(self.snippets.is_empty(), |el| {
                        el.child(
                            div()
                                .p_3()
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child("Aucun favori enregistré. Sauvegarde tes requêtes fréquentes ici."),
                        )
                    })
                    .children(self.snippets.iter().enumerate().map(|(i, snip)| {
                        let sql_load = snip.sql.clone();
                        let title_load = snip.title.clone();
                        let id_del = snip.id.clone();
                        let eng_tag = snip.engine.map(|e| e.short_tag());
                        div()
                            .id(("snip", i))
                            .p_2()
                            .rounded_md()
                            .bg(rgb(BG_APP))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .cursor_pointer()
                            .hover(|s| s.border_color(rgb(SKY)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.add_tab(
                                    Some(title_load.clone()),
                                    sql_load.clone(),
                                    window,
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .overflow_hidden()
                                            .children(eng_tag.map(|tag| {
                                                div()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(rgb(BG_HOVER))
                                                    .text_xs()
                                                    .text_color(rgb(SKY))
                                                    .child(tag)
                                            }))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(TEXT_MAIN))
                                                    .truncate()
                                                    .child(snip.title.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(("snip-del", i))
                                            .px_1()
                                            .text_xs()
                                            .text_color(rgb(TEXT_MUTED))
                                            .hover(|s| s.text_color(rgb(RED)))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.delete_saved_snippet(id_del.clone(), cx);
                                            }))
                                            .child("✕"),
                                    ),
                            )
                            .child(
                                div()
                                    .mt_1()
                                    .text_xs()
                                    .text_color(rgb(TEXT_SUB))
                                    .child(preview_str(&snip.sql)),
                            )
                    })),
            )
    }
}

impl Render for QueryDeckGpui {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = &self.tabs[self.active_tab_idx];
        let status_left = if let Some(name) = &self.connecting_name {
            format!("Connexion à {name}…")
        } else if active_tab.loading {
            "Exécution en cours…".to_string()
        } else if let Some(res) = &active_tab.result {
            format!("{} ligne(s) · {} ms", res.rows.len(), res.elapsed_ms)
        } else {
            "Prêt".to_string()
        };

        let has_table_results = active_tab
            .result
            .as_ref()
            .map(|r| !r.columns.is_empty())
            .unwrap_or(false)
            || active_tab.loading;
        let editor_full_height = !has_table_results;

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG_APP))
            .text_color(rgb(TEXT_MAIN))
            .track_focus(&self.focus_handle)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if let Some((start_y, start_h)) = this.resizing_editor {
                    let dy: f32 = (ev.position.y - px(start_y)).into();
                    this.editor_height = (start_h + dy).clamp(80.0, 680.0);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.resizing_editor.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &RunQuery, _, cx| {
                this.run_active_query(cx);
            }))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                this.add_tab(None, String::new(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.close_tab(this.active_tab_idx, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CancelEdit, _, cx| {
                this.finish_inline_edit(false, cx);
            }))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| {
                this.format_active_sql(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSqlFile, window, cx| {
                this.open_sql_file(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveSqlFile, _, cx| {
                this.save_sql_file(cx);
            }))
            .child(self.render_header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            // Tabs bar
                            .child(
                                div()
                                    .px_2()
                                    .pt_1p5()
                                    .bg(rgb(BG_HEADER))
                                    .border_b_1()
                                    .border_color(rgb(BORDER))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .children(self.tabs.iter().enumerate().map(|(i, tab)| {
                                        let selected = i == self.active_tab_idx;
                                        div()
                                            .id(("tab", i))
                                            .px_3()
                                            .py_1()
                                            .rounded_t_md()
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .bg(rgb(if selected { BG_APP } else { BG_HEADER }))
                                            .border_t_1()
                                            .border_l_1()
                                            .border_r_1()
                                            .border_color(rgb(if selected {
                                                BORDER
                                            } else {
                                                BG_HEADER
                                            }))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.switch_tab(i, window, cx);
                                            }))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(if selected {
                                                        TEXT_MAIN
                                                    } else {
                                                        TEXT_SUB
                                                    }))
                                                    .child(if tab.loading {
                                                        format!("● {}", tab.title)
                                                    } else {
                                                        tab.title.clone()
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .id(("tab-close", i))
                                                    .px_1()
                                                    .text_xs()
                                                    .text_color(rgb(TEXT_MUTED))
                                                    .hover(|s| s.text_color(rgb(TEXT_MAIN)))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.close_tab(i, window, cx);
                                                        },
                                                    ))
                                                    .child("✕"),
                                            )
                                    }))
                                    .child(
                                        Button::new("tab-add").small().label("+").on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.add_tab(None, String::new(), window, cx);
                                            }),
                                        ),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        Button::new("btn-open-sql")
                                            .small()
                                            .label("Ouvrir .sql")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_sql_file(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("btn-save-sql")
                                            .small()
                                            .label("Enregistrer")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.save_sql_file(cx);
                                            })),
                                    ),
                            )
                            // Global error
                            .children(self.global_error.clone().map(|err| {
                                let err_copy = err.clone();
                                div()
                                    .px_3()
                                    .py_1p5()
                                    .bg(rgba(0x7f1d1d66))
                                    .border_b_1()
                                    .border_color(rgb(RED))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(rgb(RED))
                                    .child(div().flex_1().min_w_0().child(err))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                Button::new("err-copy")
                                                    .small()
                                                    .label("Copier")
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    err_copy.clone(),
                                                                ),
                                                            );
                                                            this.toast =
                                                                Some("Erreur copiée".into());
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("err-dismiss")
                                                    .small()
                                                    .label("✕")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.global_error = None;
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                            }))
                            // Code Editor: full height when no SELECT table results; draggable split otherwise
                            .when(self.show_editor || editor_full_height, |el| {
                                el.child(
                                    div()
                                        .w_full()
                                        .border_b_1()
                                        .border_color(rgb(BORDER))
                                        .when(editor_full_height, |d| d.flex_1().min_h(px(140.)))
                                        .when(!editor_full_height, |d| {
                                            d.h(px(self.editor_height)).flex_shrink_0()
                                        })
                                        .child(
                                            Editor::new(&self.editor_state)
                                                .h_full()
                                                .bordered(false),
                                        ),
                                )
                            })
                            // Draggable resize handle between Editor and Results
                            .when(self.show_editor && !editor_full_height, |el| {
                                let is_dragging = self.resizing_editor.is_some();
                                el.child(
                                    div()
                                        .id("editor-resize-handle")
                                        .h(px(6.))
                                        .w_full()
                                        .flex_shrink_0()
                                        .cursor_row_resize()
                                        .bg(if is_dragging {
                                            rgb(SKY)
                                        } else {
                                            rgb(BG_HEADER)
                                        })
                                        .hover(|s| s.bg(rgb(SKY)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                                let y: f32 = ev.position.y.into();
                                                this.resizing_editor = Some((y, this.editor_height));
                                                cx.notify();
                                            }),
                                        ),
                                )
                            })
                            // Results (compact banner when DML/DDL/error with no table, full flex_1 when table)
                            .when(has_table_results, |el| el.child(self.render_results(cx)))
                            .when(!has_table_results, |el| {
                                let tab = &self.tabs[self.active_tab_idx];
                                el.children(tab.error.clone().map(|err| {
                                    let err_copy = err.clone();
                                    div()
                                        .max_h(px(140.))
                                        .id("dml-err")
                                        .overflow_y_scroll()
                                        .p_3()
                                        .bg(rgba(0x7f1d1d44))
                                        .border_t_1()
                                        .border_color(rgb(RED))
                                        .flex()
                                        .items_start()
                                        .justify_between()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .text_color(rgb(RED))
                                                .child(err),
                                        )
                                        .child(
                                            Button::new("btn-copy-dml-err")
                                                .small()
                                                .label("Copier")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            err_copy.clone(),
                                                        ),
                                                    );
                                                    this.toast = Some("Erreur copiée".into());
                                                    cx.notify();
                                                })),
                                        )
                                }))
                                .children(tab.result.as_ref().map(|r| {
                                    div()
                                        .px_3()
                                        .py_2()
                                        .bg(rgba(0x10b9811a))
                                        .border_t_1()
                                        .border_color(rgb(BORDER))
                                        .text_xs()
                                        .text_color(rgb(EMERALD))
                                        .child(format!(
                                            "Requête exécutée avec succès — {} ligne(s) affectée(s) ({} ms).",
                                            r.rows_affected, r.elapsed_ms
                                        ))
                                }))
                            }),
                    )
                    .when(self.show_history, |el| el.child(self.render_history(cx)))
                    .when(self.show_snippets, |el| el.child(self.render_snippets(cx))),
            )
            // Status bar
            .child(
                div()
                    .h(px(26.))
                    .px_3()
                    .bg(rgb(BG_HEADER))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .child(status_left)
                            .children(self.toast.clone().map(|t| {
                                div().text_color(rgb(EMERALD)).child(t)
                            })),
                    )
                    .child(format!(
                        "QueryDeck GPUI v0.1.0 · {} onglet(s) · Full Rust GPU",
                        self.tabs.len()
                    )),
            )
            .children(self.conn_modal.as_ref().map(|modal| {
                render_conn_modal(
                    modal,
                    cx,
                    |this, cx| {
                        this.conn_modal = None;
                        cx.notify();
                    },
                    |this, eng, window, cx| {
                        if let Some(m) = &mut this.conn_modal {
                            m.engine = eng;
                            let def_port = eng.default_port();
                            if def_port > 0 {
                                m.port.update(cx, |input, cx| {
                                    input.set_value(def_port.to_string(), window, cx);
                                });
                            }
                            if eng == DbEngine::Oracle && !m.tns_loaded_once {
                                m.load_default_tns();
                            }
                        }
                        cx.notify();
                    },
                    |this, env, cx| {
                        if let Some(m) = &mut this.conn_modal {
                            m.environment = env;
                        }
                        cx.notify();
                    },
                    |this, cx| {
                        if let Some(m) = &mut this.conn_modal {
                            m.read_only = !m.read_only;
                        }
                        cx.notify();
                    },
                    |this, cx| {
                        if let Some(m) = &mut this.conn_modal {
                            m.ssh_enabled = !m.ssh_enabled;
                        }
                        cx.notify();
                    },
                    |this, cx| this.browse_tnsnames_file(cx),
                    |this, entry, window, cx| {
                        if let Some(m) = &mut this.conn_modal {
                            m.apply_tns_entry(&entry, window, cx);
                        }
                        cx.notify();
                    },
                    |this, cx| this.test_modal_connection(cx),
                    |this, connect_now, cx| this.save_modal_connection(connect_now, cx),
                )
            }))
            .children(self.insert_modal.as_ref().map(|modal| {
                render_insert_row_modal(
                    modal,
                    cx,
                    |this, cx| {
                        this.insert_modal = None;
                        cx.notify();
                    },
                    |this, window, cx| this.submit_insert_row(window, cx),
                )
            }))
            .children(self.dump_modal.as_ref().map(|modal| {
                render_dump_modal(
                    modal,
                    cx,
                    |this, cx| {
                        if this.dump_modal.as_ref().map(|m| !m.running).unwrap_or(true) {
                            this.dump_modal = None;
                            cx.notify();
                        }
                    },
                    |this, mode: DumpMode, cx| {
                        if let Some(m) = &mut this.dump_modal {
                            m.mode = mode;
                            cx.notify();
                        }
                    },
                    |this, cx| {
                        if let Some(m) = &mut this.dump_modal {
                            m.include_drop = !m.include_drop;
                            cx.notify();
                        }
                    },
                    |this, cx| {
                        if let Some(m) = &mut this.dump_modal {
                            m.select_all();
                            cx.notify();
                        }
                    },
                    |this, cx| {
                        if let Some(m) = &mut this.dump_modal {
                            m.select_none();
                            cx.notify();
                        }
                    },
                    |this, name, cx| {
                        if let Some(m) = &mut this.dump_modal {
                            m.toggle_table(&name);
                            cx.notify();
                        }
                    },
                    |this, cx| this.start_database_dump(cx),
                    |this, _cx| {
                        if let Some(m) = &this.dump_modal {
                            m.request_cancel();
                        }
                    },
                )
            }))
            .children(self.pending_dangerous_query.as_ref().map(|pending| {
                let is_prod = pending.env == EnvironmentTag::Prod;
                let accent = if is_prod { RED } else { AMBER };
                let (env_lbl, _) = env_badge(&pending.env);
                let title = if is_prod {
                    "Requête sensible en PRODUCTION"
                } else {
                    "Requête sensible en STAGING"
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
                            .w(px(540.))
                            .rounded_lg()
                            .bg(rgb(BG_PANEL))
                            .border_2()
                            .border_color(rgb(accent))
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
                                    .bg(if is_prod {
                                        rgba(0x7f1d1d44)
                                    } else {
                                        rgba(0x78350f44)
                                    })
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
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(rgb(accent))
                                                    .text_xs()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(BG_APP))
                                                    .child(env_lbl),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(TEXT_MAIN))
                                                    .child(title),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(TEXT_SUB))
                                            .child(pending.conn_name.clone()),
                                    ),
                            )
                            // Body
                            .child(
                                div()
                                    .p_4()
                                    .flex()
                                    .flex_col()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .children(pending.reasons.iter().map(|r| {
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(accent))
                                                    .child(format!("⚠ {r}"))
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("danger-sql-preview")
                                            .max_h(px(180.))
                                            .overflow_y_scroll()
                                            .p_3()
                                            .rounded_md()
                                            .bg(rgb(BG_APP))
                                            .border_1()
                                            .border_color(rgb(BORDER))
                                            .text_xs()
                                            .text_color(rgb(TEXT_MAIN))
                                            .child(pending.sql.clone()),
                                    ),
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
                                    .child(
                                        Button::new("btn-danger-cancel")
                                            .small()
                                            .label("Annuler")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.pending_dangerous_query = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("btn-danger-confirm")
                                            .danger()
                                            .small()
                                            .label("Exécuter quand même")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.confirm_dangerous_query(cx);
                                            })),
                                    ),
                            ),
                    )
            }))
    }
}

fn format_select_preview(
    engine: DbEngine,
    database: &str,
    table: &str,
    limit: usize,
    offset: usize,
    order_col: Option<&str>,
    order_asc: bool,
) -> String {
    let dir = if order_asc { "ASC" } else { "DESC" };
    match engine {
        DbEngine::MariaDb => {
            let ord = order_col
                .map(|c| format!(" ORDER BY `{c}` {dir}"))
                .unwrap_or_default();
            format!("SELECT * FROM `{database}`.`{table}`{ord} LIMIT {limit} OFFSET {offset};")
        }
        DbEngine::Postgres => {
            let ord = order_col
                .map(|c| format!(" ORDER BY \"{c}\" {dir}"))
                .unwrap_or_default();
            format!("SELECT * FROM \"{database}\".\"{table}\"{ord} LIMIT {limit} OFFSET {offset};")
        }
        DbEngine::Sqlite => {
            let ord = order_col
                .map(|c| format!(" ORDER BY \"{c}\" {dir}"))
                .unwrap_or_default();
            format!("SELECT * FROM \"{table}\"{ord} LIMIT {limit} OFFSET {offset};")
        }
        DbEngine::SqlServer => {
            let ord = order_col
                .map(|c| format!("ORDER BY [{c}] {dir}"))
                .unwrap_or_else(|| "ORDER BY (SELECT NULL)".into());
            let target = match table.split_once('.') {
                Some((s, t)) => format!("[{database}].[{s}].[{t}]"),
                None => format!("[{database}].[dbo].[{table}]"),
            };
            format!("SELECT * FROM {target} {ord} OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY;")
        }
        DbEngine::Oracle => {
            let ord = order_col
                .map(|c| format!(" ORDER BY \"{c}\" {dir}"))
                .unwrap_or_default();
            format!(
                "SELECT * FROM \"{database}\".\"{table}\"{ord} OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY"
            )
        }
    }
}

fn format_sql_literal(cell: &CellValue) -> String {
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
        CellValue::Bytes(n) => format!("/* BLOB {n} B */"),
    }
}

fn format_update_sql(req: &CellUpdateRequest) -> String {
    let db = req.database.replace('`', "``");
    let tbl = req.table.replace('`', "``");
    let col = req.column.replace('`', "``");
    let set_val = match &req.new_value {
        Some(v) => format!("'{}'", v.replace('\'', "''")),
        None => "NULL".into(),
    };
    let where_clause = req
        .primary_keys
        .iter()
        .map(|(k, v)| {
            let kq = k.replace('`', "``");
            if matches!(v, CellValue::Null) {
                format!("`{kq}` IS NULL")
            } else {
                format!("`{kq}` = {}", format_sql_literal(v))
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    format!("UPDATE `{db}`.`{tbl}` SET `{col}` = {set_val} WHERE {where_clause} LIMIT 1;")
}

fn detect_editable_table(
    sql: &str,
    active_db: &str,
    schema: Option<&SchemaTree>,
    result: &QueryResult,
) -> Option<EditTarget> {
    let upper = sql.to_ascii_uppercase();
    if !upper.trim_start().starts_with("SELECT")
        || upper.contains(" JOIN ")
        || upper.contains(" UNION ")
        || upper.contains(" GROUP BY ")
    {
        return None;
    }

    let from_pos = upper.find(" FROM ")?;
    let after_from = sql[from_pos + 6..].trim_start();
    let token_end = after_from
        .find(|c: char| c.is_whitespace() || c == ';' || c == ',')
        .unwrap_or(after_from.len());
    let raw_target = &after_from[..token_end];
    if raw_target.is_empty() {
        return None;
    }

    let unquote = |s: &str| s.trim().trim_matches('`').trim_matches('"').to_string();
    let (db, table) = match raw_target.split_once('.') {
        Some((d, t)) => (unquote(d), unquote(t)),
        None => (active_db.to_string(), unquote(raw_target)),
    };
    if db.is_empty() || table.is_empty() {
        return None;
    }

    let schema = schema?;
    let table_meta = schema
        .tables
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(&table))?;
    let pks: Vec<String> = table_meta
        .columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| c.name.clone())
        .collect();
    if pks.is_empty() {
        return None;
    }

    // Ensure every PK column is present in the SELECT result
    let all_pks_present = pks
        .iter()
        .all(|pk| result.columns.iter().any(|c| c.name == *pk));
    if !all_pks_present {
        return None;
    }

    Some(EditTarget {
        database: db,
        table: table_meta.name.clone(),
        primary_keys: pks,
    })
}

fn env_badge(env: &EnvironmentTag) -> (&'static str, u32) {
    match env {
        EnvironmentTag::Local => ("LOCAL", TEXT_SUB),
        EnvironmentTag::Dev => ("DEV", SKY),
        EnvironmentTag::Staging => ("STAGING", AMBER),
        EnvironmentTag::Prod => ("PROD", RED),
    }
}

fn smart_col_width(name: &str, type_name: &str) -> f32 {
    let min_from_name = (name.len() as f32 * 7.5 + 28.0).clamp(72.0, 220.0);
    let base: f32 = match type_name.to_ascii_uppercase().as_str() {
        "BIT" | "BOOL" | "BOOLEAN" | "TINYINT" => 78.0,
        "SMALLINT" | "INT" | "MEDIUMINT" | "BIGINT" | "INT UNSIGNED" | "BIGINT UNSIGNED" => 96.0,
        "FLOAT" | "DOUBLE" | "DECIMAL" | "NEWDECIMAL" => 110.0,
        "DATE" => 106.0,
        "DATETIME" | "TIMESTAMP" => 158.0,
        _ => 170.0,
    };
    base.max(min_from_name)
}

fn format_cell_preview(cell: &CellValue) -> String {
    preview_str(&format_cell(cell))
}

fn preview_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(124));
    for (i, ch) in raw.chars().enumerate() {
        if i >= 120 {
            out.push('…');
            break;
        }
        match ch {
            '\n' | '\r' | '\t' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

fn format_cell(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => "NULL".into(),
        CellValue::Bool(b) => if *b { "true" } else { "false" }.into(),
        CellValue::Int(i) => i.to_string(),
        CellValue::UInt(u) => u.to_string(),
        CellValue::Float(f) => f.to_string(),
        CellValue::Decimal(s)
        | CellValue::Text(s)
        | CellValue::Json(s)
        | CellValue::Date(s)
        | CellValue::Timestamp(s) => s.clone(),
        CellValue::Bytes(n) => format!("<BLOB {n} B>"),
    }
}

fn try_pretty_json(raw: &str) -> Option<String> {
    let t = raw.trim();
    if !t.starts_with('{') && !t.starts_with('[') {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(t)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
}

fn result_to_csv(result: &QueryResult) -> String {
    let esc = |s: &str| {
        if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s.to_string()
        }
    };
    let mut lines = Vec::with_capacity(result.rows.len() + 1);
    lines.push(
        result
            .columns
            .iter()
            .map(|c| esc(&c.name))
            .collect::<Vec<_>>()
            .join(","),
    );
    for row in &result.rows {
        lines.push(
            row.iter()
                .map(|c| match c {
                    CellValue::Null => String::new(),
                    other => esc(&format_cell(other)),
                })
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    lines.join("\r\n")
}

fn main() {
    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);

        cx.bind_keys([
            KeyBinding::new("ctrl-enter", RunQuery, None),
            KeyBinding::new("ctrl-t", NewTab, None),
            KeyBinding::new("ctrl-w", CloseTab, None),
            KeyBinding::new("escape", CancelEdit, None),
            KeyBinding::new("ctrl-shift-f", FormatSql, None),
            KeyBinding::new("ctrl-o", OpenSqlFile, None),
            KeyBinding::new("ctrl-s", SaveSqlFile, None),
        ]);

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(820.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("QueryDeck GPUI".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| QueryDeckGpui::new(window, cx))
        })
        .expect("failed to open QueryDeck GPUI window");
    });
}
