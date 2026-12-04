use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use querydeck_core::{ConnectionConfig, DbEngine, EnvironmentTag, SshTunnelConfig};

const BG_APP: u32 = 0x09090b;
const BG_PANEL: u32 = 0x18181b;
const BG_HOVER: u32 = 0x27272a;
const BORDER: u32 = 0x27272a;
const TEXT_MAIN: u32 = 0xf4f4f5;
const TEXT_SUB: u32 = 0xa1a1aa;
const TEXT_MUTED: u32 = 0x71717a;
const SKY: u32 = 0x38bdf8;
const EMERALD: u32 = 0x34d399;
const RED: u32 = 0xf87171;

pub struct ConnModalState {
    pub editing_id: Option<String>,
    pub has_password: bool,
    pub engine: DbEngine,
    pub environment: EnvironmentTag,
    pub ssh_enabled: bool,

    pub name: Entity<InputState>,
    pub group: Entity<InputState>,
    pub host: Entity<InputState>,
    pub port: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
    pub database: Entity<InputState>,

    pub ssh_host: Entity<InputState>,
    pub ssh_port: Entity<InputState>,
    pub ssh_username: Entity<InputState>,
    pub ssh_key: Entity<InputState>,

    pub testing: bool,
    pub test_result: Option<Result<String, String>>,
}

impl ConnModalState {
    pub fn new_empty(window: &mut Window, cx: &mut App) -> Self {
        Self {
            editing_id: None,
            has_password: false,
            engine: DbEngine::MariaDb,
            environment: EnvironmentTag::Local,
            ssh_enabled: false,
            name: cx.new(|cx| InputState::new(window, cx).default_value("MariaDB Local")),
            group: cx.new(|cx| InputState::new(window, cx).placeholder("Ex: Perso, Clients, Prod")),
            host: cx.new(|cx| InputState::new(window, cx).default_value("127.0.0.1")),
            port: cx.new(|cx| InputState::new(window, cx).default_value("3306")),
            username: cx.new(|cx| InputState::new(window, cx).default_value("root")),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Optionnel")
                    .masked(true)
            }),
            database: cx.new(|cx| InputState::new(window, cx).placeholder("Optionnel")),
            ssh_host: cx.new(|cx| {
                InputState::new(window, cx).placeholder("ex: mon-serveur.com ou alias ~/.ssh/config")
            }),
            ssh_port: cx.new(|cx| InputState::new(window, cx).default_value("22")),
            ssh_username: cx.new(|cx| InputState::new(window, cx).placeholder("ex: ubuntu")),
            ssh_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Optionnel (sinon ~/.ssh/config & ssh-agent)")
            }),
            testing: false,
            test_result: None,
        }
    }

    pub fn from_config(cfg: &ConnectionConfig, window: &mut Window, cx: &mut App) -> Self {
        let ssh = cfg.ssh_tunnel.as_ref();
        Self {
            editing_id: Some(cfg.id.clone()),
            has_password: cfg.has_password,
            engine: cfg.engine,
            environment: cfg.environment.clone(),
            ssh_enabled: ssh.map(|s| s.enabled).unwrap_or(false),
            name: cx.new(|cx| InputState::new(window, cx).default_value(cfg.name.clone())),
            group: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(cfg.group.clone().unwrap_or_default())
                    .placeholder("Ex: Perso, Clients, Prod")
            }),
            host: cx.new(|cx| InputState::new(window, cx).default_value(cfg.host.clone())),
            port: cx.new(|cx| InputState::new(window, cx).default_value(cfg.port.to_string())),
            username: cx.new(|cx| InputState::new(window, cx).default_value(cfg.username.clone())),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(if cfg.has_password {
                        "•••••••• (laisser vide pour conserver)"
                    } else {
                        "Optionnel"
                    })
                    .masked(true)
            }),
            database: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(cfg.database.clone().unwrap_or_default())
                    .placeholder("Optionnel")
            }),
            ssh_host: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ssh.map(|s| s.host.clone()).unwrap_or_default())
                    .placeholder("ex: mon-serveur.com ou alias ~/.ssh/config")
            }),
            ssh_port: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ssh.map(|s| s.port).unwrap_or(22).to_string())
            }),
            ssh_username: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ssh.map(|s| s.username.clone()).unwrap_or_default())
                    .placeholder("ex: ubuntu")
            }),
            ssh_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(
                        ssh.and_then(|s| s.identity_file.clone())
                            .unwrap_or_default(),
                    )
                    .placeholder("Optionnel (sinon ~/.ssh/config & ssh-agent)")
            }),
            testing: false,
            test_result: None,
        }
    }

    pub fn to_config(&self, cx: &App) -> Result<ConnectionConfig, String> {
        let is_sqlite = self.engine == DbEngine::Sqlite;
        let port: u16 = if is_sqlite {
            0
        } else {
            self.port
                .read(cx)
                .value()
                .trim()
                .parse()
                .map_err(|_| "Port invalide".to_string())?
        };

        let raw_pwd = self.password.read(cx).value().to_string();
        let password = if is_sqlite {
            None
        } else if self.editing_id.is_some() {
            if raw_pwd.is_empty() {
                None
            } else {
                Some(raw_pwd)
            }
        } else if raw_pwd.is_empty() {
            None
        } else {
            Some(raw_pwd)
        };

        let db_val = self.database.read(cx).value().trim().to_string();
        let ssh_tunnel = if !is_sqlite && self.ssh_enabled {
            let ssh_port: u16 = self
                .ssh_port
                .read(cx)
                .value()
                .trim()
                .parse()
                .map_err(|_| "Port SSH invalide".to_string())?;
            let key_val = self.ssh_key.read(cx).value().trim().to_string();
            Some(SshTunnelConfig {
                enabled: true,
                host: self.ssh_host.read(cx).value().trim().to_string(),
                port: ssh_port,
                username: self.ssh_username.read(cx).value().trim().to_string(),
                identity_file: if key_val.is_empty() {
                    None
                } else {
                    Some(key_val)
                },
            })
        } else {
            None
        };

        let group_val = self.group.read(cx).value().trim().to_string();

        Ok(ConnectionConfig {
            id: self.editing_id.clone().unwrap_or_default(),
            name: self.name.read(cx).value().trim().to_string(),
            group: if group_val.is_empty() {
                None
            } else {
                Some(group_val)
            },
            engine: self.engine,
            host: if is_sqlite {
                String::new()
            } else {
                self.host.read(cx).value().trim().to_string()
            },
            port,
            username: if is_sqlite {
                String::new()
            } else {
                self.username.read(cx).value().trim().to_string()
            },
            password,
            has_password: self.has_password,
            database: if db_val.is_empty() {
                None
            } else {
                Some(db_val)
            },
            environment: self.environment.clone(),
            ssh_tunnel,
        })
    }
}

pub fn render_conn_modal<V: 'static>(
    modal: &ConnModalState,
    cx: &mut Context<V>,
    on_close: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_set_engine: impl Fn(&mut V, DbEngine, &mut Window, &mut Context<V>) + Clone + 'static,
    on_set_env: impl Fn(&mut V, EnvironmentTag, &mut Context<V>) + Clone + 'static,
    on_toggle_ssh: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_test: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_save: impl Fn(&mut V, bool, &mut Context<V>) + Clone + 'static,
) -> impl IntoElement {
    let title = if modal.editing_id.is_some() {
        "Modifier la connexion"
    } else {
        "Nouvelle connexion"
    };

    let engines = [
        ("MariaDB / MySQL", DbEngine::MariaDb),
        ("PostgreSQL", DbEngine::Postgres),
        ("SQLite", DbEngine::Sqlite),
        ("SQL Server", DbEngine::SqlServer),
        ("Oracle", DbEngine::Oracle),
    ];

    let envs = [
        ("Local", EnvironmentTag::Local),
        ("Dev", EnvironmentTag::Dev),
        ("Staging", EnvironmentTag::Staging),
        ("Prod", EnvironmentTag::Prod),
    ];

    let is_sqlite = modal.engine == DbEngine::Sqlite;
    let is_oracle = modal.engine == DbEngine::Oracle;
    let on_save_only = on_save.clone();
    let on_save_connect = on_save;

    // Backdrop + centered dialog
    div()
        .absolute()
        .inset_0()
        .bg(rgba(0x000000aa))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(520.))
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
                                .child(title),
                        )
                        .child(
                            Button::new("modal-close")
                                .small()
                                .label("✕")
                                .on_click(cx.listener(move |this, _, _, cx| on_close(this, cx))),
                        ),
                )
                // Body
                .child(
                    div()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        // Engine selector
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label("Moteur SGBD"))
                                .child(div().flex().flex_wrap().gap_1p5().children(
                                    engines.into_iter().enumerate().map(|(i, (lbl, eng))| {
                                        let active = modal.engine == eng;
                                        let cb = on_set_engine.clone();
                                        div()
                                            .id(("eng-btn", i))
                                            .px_2p5()
                                            .py_1()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .text_xs()
                                            .bg(rgb(if active { SKY } else { BG_HOVER }))
                                            .text_color(rgb(if active { BG_APP } else { TEXT_SUB }))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cb(this, eng, window, cx);
                                            }))
                                            .child(lbl)
                                    }),
                                )),
                        )
                        // Name + Group
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Nom du profil"))
                                        .child(Input::new(&modal.name).small()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Groupe (optionnel)"))
                                        .child(Input::new(&modal.group).small()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label("Environnement"))
                                .child(
                                    div().flex().gap_1p5().children(envs.into_iter().enumerate().map(
                                        |(i, (lbl, env))| {
                                            let active = modal.environment == env;
                                            let cb = on_set_env.clone();
                                            div()
                                                .id(("env-btn", i))
                                                .px_2p5()
                                                .py_1()
                                                .rounded_sm()
                                                .cursor_pointer()
                                                .text_xs()
                                                .bg(rgb(if active { SKY } else { BG_HOVER }))
                                                .text_color(rgb(if active {
                                                    BG_APP
                                                } else {
                                                    TEXT_SUB
                                                }))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cb(this, env.clone(), cx);
                                                }))
                                                .child(lbl)
                                        },
                                    )),
                                ),
                        )
                        // Host + Port (hidden for SQLite)
                        .when(!is_sqlite, |el| {
                            el.child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(field_label("Hôte"))
                                            .child(Input::new(&modal.host).small()),
                                    )
                                    .child(
                                        div()
                                            .w(px(100.))
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(field_label("Port"))
                                            .child(Input::new(&modal.port).small()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(field_label("Utilisateur"))
                                            .child(Input::new(&modal.username).small()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(field_label("Mot de passe (keyring Windows)"))
                                            .child(Input::new(&modal.password).small()),
                                    ),
                            )
                        })
                        // Database / Service Name or SQLite file path
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label(if is_sqlite {
                                    "Chemin du fichier SQLite (ex: C:\\data\\app.db)"
                                } else if is_oracle {
                                    "Service Name / Alias TNS (ex: ORCLPDB1 ou alias tnsnames.ora)"
                                } else {
                                    "Base par défaut (optionnel)"
                                }))
                                .child(Input::new(&modal.database).small()),
                        )
                        // SSH Tunnel Section (hidden for SQLite)
                        .when(!is_sqlite, |el| {
                            el.child(
                                div()
                                    .mt_1()
                                    .p_3()
                                    .rounded_md()
                                    .bg(rgb(BG_APP))
                                    .border_1()
                                    .border_color(rgb(if modal.ssh_enabled { SKY } else { BORDER }))
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(if modal.ssh_enabled {
                                                        SKY
                                                    } else {
                                                        TEXT_SUB
                                                    }))
                                                    .child("Tunnel SSH (OpenSSH)"),
                                            )
                                            .child(
                                                Button::new("btn-toggle-ssh")
                                                    .small()
                                                    .label(if modal.ssh_enabled {
                                                        "Activé ✓"
                                                    } else {
                                                        "Activer"
                                                    })
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        on_toggle_ssh(this, cx);
                                                    })),
                                            ),
                                    )
                                    .when(modal.ssh_enabled, |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Hôte SSH"))
                                                        .child(Input::new(&modal.ssh_host).small()),
                                                )
                                                .child(
                                                    div()
                                                        .w(px(90.))
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Port SSH"))
                                                        .child(Input::new(&modal.ssh_port).small()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Utilisateur SSH"))
                                                        .child(
                                                            Input::new(&modal.ssh_username).small(),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label(
                                                            "Clé privée (optionnel)",
                                                        ))
                                                        .child(Input::new(&modal.ssh_key).small()),
                                                ),
                                        )
                                    }),
                            )
                        })
                        // Test result banner
                        .children(modal.test_result.as_ref().map(|res| {
                            let (ok, msg) = match res {
                                Ok(m) => (true, m.clone()),
                                Err(e) => (false, e.clone()),
                            };
                            div()
                                .p_2()
                                .rounded_sm()
                                .bg(if ok {
                                    rgba(0x10b98122)
                                } else {
                                    rgba(0x7f1d1d44)
                                })
                                .border_1()
                                .border_color(rgb(if ok { EMERALD } else { RED }))
                                .text_xs()
                                .text_color(rgb(if ok { EMERALD } else { RED }))
                                .child(msg)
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
                        .items_center()
                        .justify_between()
                        .child(
                            Button::new("modal-test")
                                .small()
                                .disabled(modal.testing)
                                .label(if modal.testing { "Test…" } else { "Tester" })
                                .on_click(cx.listener(move |this, _, _, cx| on_test(this, cx))),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    Button::new("modal-save")
                                        .small()
                                        .disabled(modal.testing)
                                        .label("Enregistrer")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            on_save_only(this, false, cx);
                                        })),
                                )
                                .child(
                                    Button::new("modal-save-connect")
                                        .primary()
                                        .small()
                                        .disabled(modal.testing)
                                        .label("Enregistrer & Connecter")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            on_save_connect(this, true, cx);
                                        })),
                                ),
                        ),
                ),
        )
}

fn field_label(text: &'static str) -> impl IntoElement {
    div().text_xs().text_color(rgb(TEXT_MUTED)).child(text)
}
