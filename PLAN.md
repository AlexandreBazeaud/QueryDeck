# QueryDeck — Plan d'architecture et de développement

## 1. Vision & Objectifs

Créer **QueryDeck**, une alternative **gratuite, open-source et ultra-performante** à DataGrip (sans abonnement ni lourdeur JVM), en adoptant une stratégie **moteur unique + double interface** :

* **Un seul cœur métier en Rust (`core`)** : connexions, introspection de schéma, exécution asynchrone, annulation de requêtes, pagination, historique, exports.
* **Deux interfaces légères** branchées sur ce cœur pour comparer concrètement leurs performances et leur ergonomie sur de vraies bases :
  1. **Version Full Rust (`ui-native`)** : binaire 100 % natif, empreinte RAM minimale, zéro WebView.
  2. **Version Tauri v2 (`ui-tauri` + `web`)** : backend Rust + UI moderne TypeScript (éditeur SQL niveau IDE + grille virtualisée).

---

## 2. Architecture globale

```mermaid
flowchart TD
    subgraph UIs["Interfaces Desktop (.exe Windows)"]
        Tauri["ui-tauri (Pont IPC Tauri v2)"]
        Frontend["frontend (UI embarquée : TypeScript + CodeMirror 6)"]
        Native["ui-native (Full Rust : egui)"]
        Frontend <-->|"IPC / Binaire"| Tauri
    end

    subgraph Core["crates/core (100 % Rust partagé)"]
        ConnMgr["Connection Manager & Pools"]
        Schema["Introspection & Cache Schéma"]
        Runner["Query Runner (async, cancel, pagination)"]
        Storage["Config, Historique & Secrets (keyring)"]
        Export["Export CSV / JSON / SQL"]
    end

    subgraph Drivers["Drivers Natifs (sqlx)"]
        MA["MariaDB (v1 prioritaire)"]
        PG["PostgreSQL (v2)"]
        SL["SQLite (v2)"]
    end

    Native --> Core
    Tauri --> Core
    ConnMgr --> Drivers
    Schema --> Drivers
    Runner --> Drivers
```

### Structure du dépôt (Cargo Workspace)

```text
d:\Code\database\
├── Cargo.toml                  # Workspace Rust
├── PLAN.md                     # Ce document
├── crates/
│   ├── core/                   # Moteur DB pur Rust (0 dépendance UI)
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── model.rs        # CellValue, QueryResult, SchemaTree, ColumnMeta
│   │       ├── driver/         # Trait DatabaseDriver + impls (sqlite, postgres, mysql)
│   │       ├── runner.rs       # Exécution async, CancellationToken, pagination
│   │       ├── schema.rs       # Introspection & cache pour autocomplétion
│   │       ├── storage.rs      # Profils de connexion, historique, keyring OS
│   │       └── export.rs       # Export CSV, JSON, SQL INSERT
│   ├── ui-native/              # Version 2 : Full Rust (egui)
│   └── ui-tauri/               # Version 1 (MVP) : App Desktop Tauri v2
└── frontend/                   # UI Desktop embarquée dans ui-tauri (TypeScript)
    ├── package.json
    └── src/
        ├── components/         # Sidebar, Tabs, DataGrid, StatusBar
        ├── editor/             # CodeMirror 6 + autocomplétion SQL
        └── api/                # Appels typés vers ui-tauri
```

---

## 3. Prérequis environnement (Windows)

État constaté sur la machine :
* **Node.js** : déjà installé (`v26.5.0`).
* **Rust / Cargo** : à installer via [rustup.rs](https://rustup.rs/) (avec la toolchain `stable-x86_64-pc-windows-msvc`).
* **Build Tools C++** : Visual Studio Build Tools (nécessaire pour compiler Rust sous Windows).
* **WebView2** : préinstallé sur Windows 10/11 (requis uniquement par `ui-tauri`).
* *(Optionnel)* **Docker** : pratique pour lancer des instances PostgreSQL et MySQL de test en local.

---

## 4. Conception détaillée du cœur partagé (`crates/core`)

Tout ce qui est complexe et critique pour la performance vit ici :

### 4.1 Abstraction SGBD (`DatabaseDriver`)
Un trait asynchrone unique implémenté par chaque moteur (via `sqlx` pour démarrer) :
* `connect(config) -> Result<ConnectionHandle>`
* `test_connection(config) -> Result<ServerInfo>`
* `list_databases() -> Result<Vec<DatabaseMeta>>`
* `get_schema_tree(db) -> Result<SchemaTree>` *(schémas, tables, vues, colonnes, types, PK/FK, index)*
* `execute_query(sql, options, cancel_token) -> Result<QueryResult>`
* `fetch_table_page(table, limit, offset, sort, filter) -> Result<QueryResult>`

### 4.2 Modèle de données canonique (`CellValue`)
Évite de tout convertir en chaînes de caractères trop tôt et garantit un tri/formatage fidèle :
* `Null`
* `Bool(bool)`
* `Int(i64)` / `Float(f64)` / `Decimal(String)`
* `Text(String)`
* `Json(String)`
* `Date(String)` / `Timestamp(String)`
* `Bytes(Vec<u8>)` *(affiché en hex/taille sans saturer l'UI)*

### 4.3 Performance & Sécurité
* **Pagination automatique** côté `core` (ex. 500 lignes par page par défaut, chargement à la demande) pour ne jamais figer l'interface sur un `SELECT *` d'une table de 10M de lignes.
* **Annulation réelle** des requêtes longues (`CancellationToken` + `KILL QUERY` / `pg_cancel_backend`).
* **Mots de passe chiffrés** dans le gestionnaire d'identifiants natif Windows via la crate `keyring` (jamais en clair dans un fichier JSON).
* **Badges d'environnement** par connexion (`Local`, `Dev`, `Staging`, `Prod` avec code couleur + confirmation avant `DROP`/`DELETE` sans `WHERE` en prod).

---

## 5. Les deux interfaces Desktop (MVP côte à côte)

### Version 1 (MVP prioritaire) — `ui-tauri` + `frontend/` (Desktop Hybride Rust + TypeScript)
* **Backend :** `ui-tauri` expose ~8 commandes Tauri v2 qui délèguent directement à `crates/core`. Utilisation de `tauri::ipc::Response` (binaire) pour transférer les gros résultats sans surcoût JSON.
* **UI embarquée (`frontend/`) :** **React** ou **Svelte 5** + TypeScript + Tailwind CSS (compilée dans le `.exe`, zéro serveur web).
* **Composants clés :**
  * **Éditeur SQL :** **CodeMirror 6** (`@codemirror/lang-sql`) alimenté directement par le cache de schéma MariaDB de `core` pour l'autocomplétion des tables et colonnes.
  * **Grille de données :** virtualisation verticale + horizontale (`@tanstack/react-virtual` ou `glide-data-grid`), redimensionnement de colonnes, inspecteur JSON/texte long en panneau latéral.
  * **Gestionnaire de connexions** + explorateur de schéma + multi-onglets + barre de statut.

### Version 2 — `ui-native` (Desktop Full Rust avec `egui`)
* **Framework :** **`egui` (`eframe`)** + `egui_extras::TableBuilder` (binaire ~10–15 Mo, RAM ~25–40 Mo, 60–120 FPS, zéro WebView).
* **Fonctionnalités MVP (même périmètre que `ui-tauri`) :**
  * Gestionnaire de connexions (ajout, test, sauvegarde).
  * Explorateur de schéma en arborescence (clic sur une table → aperçu paginé).
  * Éditeur SQL multi-onglets avec coloration syntaxique basique et raccourci `Ctrl+Enter`.
  * Grille de résultats virtualisée (copie cellule/ligne, tri, affichage propre des `NULL`).
  * Barre de statut (temps d'exécution, nombre de lignes, message d'erreur SQL précis).

---

## 6. Feuille de route (Roadmap)

### Phase 0 — Mise en place (0,5 jour) ✅
- [x] Installer la toolchain Rust (`rustup`, `cargo`).
- [x] Initialiser le Cargo Workspace et le dossier `frontend/` (Tauri v2).
- [x] Préparer une base **MariaDB** de test (`docker-compose.yml` + `docker/init.sql`).

### Phase 1 — Moteur `crates/core` (2–3 jours) ✅
- [x] Définir les modèles (`CellValue`, `QueryResult`, `SchemaTree`, `ConnectionConfig`).
- [x] Implémenter le driver **MariaDB** (via `sqlx` / protocole MySQL-MariaDB) : connexion, introspection (`information_schema`), exécution async, annulation (`KILL QUERY`), pagination (`fetch_table_page`) et édition sécurisée (`update_cell`).
- [x] Ajouter le stockage des profils (`keyring` Windows + JSON), l'historique et l'export CSV/JSON.
- [ ] Écrire des tests d'intégration sur MariaDB.

### Phase 2 — MVP `ui-tauri` + `frontend/` (2–3 jours) ✅
- [x] Exposer `crates/core` via commandes Tauri v2 (app Desktop `.exe` autonome).
- [x] Intégrer CodeMirror 6 + autocomplétion dynamique du schéma MariaDB.
- [x] Intégrer la grille avancée (pagination, tri, filtre, édition inline, inspecteur JSON, multi-onglets, historique).

### Phase 3 — MVP `ui-native` (`egui`) (2–3 jours) ✅
- [x] Layout IDE : sidebar gauche (connexions sauvegardées `keyring` + schéma), éditeur en haut, résultats en bas, status bar, historique.
- [x] Multi-onglets SQL + exécution asynchrone sans bloquer le thread UI (`tokio` + channel) + `KILL QUERY`.
- [x] Table virtualisée (`egui_extras::TableBuilder`) + pagination + filtre + inspecteur JSON + export CSV.

### Phase 4 — Benchmark & Choix stratégique ✅ (**Gagnant : GPUI**)

Mesures live relevées sur les 3 versions en parallèle (même base distante, plus grosse table ouverte, build `debug`) :

| Critère | `ui-gpui` (Full Rust GPU) | `ui-native` (Full Rust `egui`) | `ui-tauri` (Rust + Svelte 5) |
| :--- | :---: | :---: | :---: |
| Processus | **1** | 1 | 7 *(1 + 6 WebView2)* |
| RAM totale (WorkingSet) | **107,1 Mo** | 161,0 Mo | 410,0 Mo |
| RAM privée dédiée | **76,9 Mo** | 175,2 Mo | 211,5 Mo |
| Rendu UI | **Moderne natif DirectX (style Zed)** | Utilitaire natif | Moderne WebView |

**Décision :** On mise tout sur **`crates/core` + `crates/ui-gpui`** (100 % Rust natif GPU).

### Phase 5 — QueryDeck GPUI « Niveau DataGrip »
- [x] **Modale connexions + Tunnel SSH intégré** (`crates/core/src/tunnel.rs` via OpenSSH natif, clé privée / `~/.ssh/config` / `ssh-agent` + mots de passe MariaDB dans `keyring`).
- [x] **Raccourcis clavier IDE** (`Ctrl+Enter` exécuter, `Ctrl+T` onglet, `Ctrl+W` fermer).
- [x] **Coloration syntaxique SQL + autocomplétion** des tables et colonnes + formatage (`Ctrl+Shift+F`) + exécution sous le curseur/sélection dans `gpui-component::Editor`.
- [x] **Édition inline des cellules** (double-clic + staging + commit paramétré `update_cell`).
- [x] **Virtualisation GPU (`uniform_list`)** pour scroller 100 000+ lignes à 120 FPS.
- [ ] **EXPLAIN visuel**, **Import/Export CSV/JSON** fichier, **Diagramme ER**, support PostgreSQL/SQLite.
- [ ] Build `.exe` `--release` autonome avec icône Windows.

---

## 7. Décisions validées

1. **Nom du projet :** **QueryDeck** ✅
2. **SGBD v1 :** **MariaDB** ✅ *(extensible PostgreSQL/SQLite en v2)*.
3. **Ordre des MVP :** **`ui-tauri` + `frontend/`** en premier, puis **`ui-native` (`egui`)** ✅.
4. **Framework `frontend/` (Tauri) :** **Svelte 5 + TypeScript** ✅.
