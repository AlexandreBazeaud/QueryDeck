# QueryDeck

Client SQL desktop **natif, rapide et gratuit** (100 % Rust + [GPUI](https://www.gpui.rs/)), pensé comme une alternative légère à DataGrip sans abonnement ni lourdeur JVM/Electron.

## Téléchargement

Les exécutables Windows prêts à l'emploi (`QueryDeck-windows-x64.exe`) sont publiés automatiquement dans l'onglet **[Releases](../../releases/latest)**.

> **Compatible VDI sans GPU :** sous Windows sans carte graphique dédiée, GPUI bascule automatiquement sur le moteur logiciel DirectX 11 (WARP) intégré à Windows.

## Fonctionnalités actuelles

* **Moteur MariaDB / MySQL natif** (`sqlx` async, pool optimisé avec `test_before_acquire`).
* **Connexions sauvegardées par groupes** : dossiers repliables, badges d'environnement (`Local`, `Dev`, `Staging`, `Prod`), et **mots de passe chiffrés** dans le Gestionnaire d'identifiants Windows (`keyring` — jamais en clair sur le disque).
* **Tunnel SSH intégré** : ouverture automatique d'un tunnel OpenSSH sans fenêtre console (`-i` clé privée, `~/.ssh/config`, `ssh-agent` Windows).
* **Explorateur de schéma rapide** : tables repliables (`▸`/`▾`) + filtre instantané.
* **Multi-onglets SQL & annulation réelle** : éditeur de code `gpui-component`, bouton **Stop (`KILL QUERY`)** qui annule vraiment la requête côté serveur.
* **Grille de résultats virtualisée GPU (`uniform_list`)** :
  * Lignes compactes (`26 px`), largeurs adaptées aux types SQL, scroll vertical (molette) + horizontal (`Shift + Molette` ou barre du bas).
  * Pagination serveur (`◀` / `▶`) et tri au clic sur colonne.
  * **Édition inline par double-clic** (sur les tables et requêtes `SELECT ... WHERE` avec clé primaire), **aperçu `Voir SQL`** avant commit, et **journalisation automatique** de chaque `UPDATE` exécuté dans l'historique.
  * Inspecteur de cellule avec formatage **JSON** automatique et export **CSV**.

## Raccourcis clavier

| Raccourci | Action |
| :--- | :--- |
| `Ctrl+Enter` | Exécuter la requête SQL active |
| `Ctrl+T` | Nouvel onglet SQL |
| `Ctrl+W` | Fermer l'onglet actif |
| `Shift + Molette` | Défilement horizontal dans la grille |
| `Double-clic` sur cellule | Éditer la cellule inline |
| `Échap` | Annuler l'édition inline en cours |

## Architecture

```text
crates/
├── core/      # Moteur DB pur Rust (drivers, tunnel SSH, keyring, historique)
└── ui-gpui/   # Interface Desktop native GPU (gpui-kit 0.12)
```

## Développement local

Prérequis : Rust `stable` (`x86_64-pc-windows-msvc`) + Visual Studio Build Tools C++.

```powershell
# Lancer en dev (dépendances GPUI optimisées -O2)
cargo run -p querydeck-gpui

# Compiler l'exécutable release autonome
cargo build --release -p querydeck-gpui
```

### Publier une nouvelle release

```powershell
git tag v0.1.0
git push origin v0.1.0
```

Le workflow [release.yml](.github/workflows/release.yml) compile et publie automatiquement `QueryDeck-windows-x64.exe` et `QueryDeck-windows-x64.zip` dans GitHub Releases.
