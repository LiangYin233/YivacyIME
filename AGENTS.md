# YivacyIME Agent Instructions

## Task scope and permissions

### Read-only requests

Do not modify code, configuration, documentation, tests, or packaged files when the user is asking a question, requesting an explanation, or asking for investigation, research, or an audit. Inspect, report, and stop.

Only edit files when the user explicitly asks to modify, implement, fix, add, remove, or execute a change (`修改`、`实施`、`执行`、`修复`、`添加`、`删除`). If intent is ambiguous, finish the read-only analysis and ask before editing.

### README changes

Do not create, modify, rename, or delete any `README` or `README.*` file without explicit user permission for that README change. General requests to implement, refactor, clean up, or update docs do not grant permission.

## Implementation conventions

### Direct implementation

Unless explicitly requested, do not add compatibility layers, legacy or migration shims, fallback paths, or defensive guards for inputs and states the current code cannot produce. Implement the requested behavior directly; if a real caller, stored format, or platform constraint genuinely requires handling, report and ask first.

### Rust unit tests

Keep unit tests in the source directory rather than creating a child directory containing only `tests.rs`. Consolidate sibling modules' unit tests into that directory's single `tests.rs` with a named `yivacy_tests!` macro arm per owning module, included from each module's `#[cfg(test)] mod tests` so suites stay scoped to their owning module and grouped by module.

### Format and protocol versions

Do not bump format, protocol, or similar artifact version numbers unless explicitly requested. Keep the existing version without adding migration or compatibility code for previous layouts.

## Concurrency and locking

### Ownership model

- **Per-process single writer**: All published-state writes go through `DataRoot::transaction`, which holds a process-local write lock; `DataRoot::stage_resource` writes only to an unreferenced staging directory beside the data root, whose dead-PID leftovers are swept on a process's first transaction. Do not add a cross-process file lock on the data root.
- **Session singletons**: Use named kernel mutexes only—`Local\YivacyIME-EngineServer`, `Local\YivacyIME-UI`, and `Local\YivacyIME-Runtime`—and `ENGINE_PIPE_NAME` with `FILE_FLAG_FIRST_PIPE_INSTANCE` (no configurable endpoint).
- **Crash consistency**: Rely on atomic single-document replacement and fixed write ordering: publish a resource directory before referencing it, remove the reference before deleting it (unreferenced `import-*` directories may remain if best-effort cleanup after Octagram replacement fails).
- **Dictionaries**: `dictionary/*.dict.yaml` sources merge flatly into `dictionary/build/dictionary.bin` plus `manifest.json` with no per-dictionary enable flag; the builder replaces the image before the manifest, and the engine maps only the image. YAML parsing stays in `yivacy_dict::importer` under `engine/crates/dict/src/importer`, gated by the `compiler` feature for production builds.
- **Settings UI**: Single-instance and the sole command entry. Lifecycle actions (engine restart, dictionary removal, model removal) mark the shell `inert` until settled; recovery renders instead of the app and disables its own controls.

### Accepted assumptions & known exposure

Do not flag these accepted conditions or triaged windows as missing concurrency protection unless the underlying assumptions change:

- Data directories are per-user; kernel mutexes are session-scoped.
- Two concurrent installers are accepted.
- The Inno Setup installer (`tools/packaging/yivacyime.iss`) stops the runtime and unregisters HKLM TSF in `PrepareToInstall`, relies on `CloseApplications=yes` and rename-aside (`MoveFileExW` on `yivacy_tsf.dll`), and uses native `regsvr32` for machine registration and per-user profile changes. The UI handles data initialization, cleanup and runtime maintenance before acquiring the singleton; a keystroke during deploy before profile activation is accepted.
- Recycled PIDs on staging directories only delay cleanup and never remove an active stage.
- Paused settings writes never touch `user.db`, and `settings_update` / `settings_restore_config` cannot overlap because recovery replaces the app on config load failure.
- Engine processes load configuration once at startup and project it in memory afterwards.
- TSF starts the engine on demand without a lease, so a keystroke during a paused settings write can start an engine.

## Workspaces, versions, and releases

### Workspaces and version ownership

ENGINE and APP use independent `x.x.x` semantic versions:

| Group | Scope | Canonical version | Local release tag |
| --- | --- | --- | --- |
| ENGINE | `engine`, including `engine/crates` and `engine/ffi` | `engine/Cargo.toml`: `workspace.package.version` | `engine-vX.Y.Z` |
| APP | `app/shared`, `app/windows`, `tools`, and `app/ui` | Root `Cargo.toml`: `workspace.package.version` | `app-vX.Y.Z` |

ENGINE uses an independent Cargo workspace in `engine/Cargo.toml`: its members inherit `version.workspace = true`, and internal ENGINE dependencies use paths. Root members, `app/ui/src-tauri`, npm package/lockfile, and Tauri config track APP. Keep `[workspace.lints]` synchronized across all three Cargo manifests (`Cargo.toml`, `engine/Cargo.toml`, `app/ui/src-tauri/Cargo.toml`).

The Windows server belongs to APP. The UI and xtask enable the dictionary compiler. Build the server without xtask to keep YAML parsing out of the server.

Use `--manifest-path engine/Cargo.toml --workspace` for ENGINE-wide Cargo commands (target dir `engine/target/`; APP uses `target/`, UI uses `app/ui/src-tauri/target/`).

### Version increments & releases

GitHub CI (`.github/workflows/release.yml`) owns semantic version increments and releases. Do not bump `ENGINE` or `APP` versions locally on regular implementation, fix, or refactor tasks unless the user explicitly asks to set or bump a version locally.

On pushes to `main`, CI runs `cargo xtask version plan --json` against the latest `engine-v*` and `app-v*` tags:
- Conventional commit types (`feat` -> `minor`; `fix`, `perf`, `refactor`, `revert` -> `patch`; `0.x` breaking changes stay `minor` and never jump to `1.0.0` automatically) and changed paths (`engine/**` -> `ENGINE`; `app/**`, `assets/**`, `tools/packaging/**`, root build manifests -> `APP`) determine the next version.
- Whenever `ENGINE` increments and `APP` has no direct increment, `APP` automatically increments by `patch` so each engine update ships a new Windows installer.
- CI synchronizes all manifests and lockfiles via `cargo xtask version set` and opens or updates a Release PR on branch `release/next`. Merging that Release PR triggers Windows verification, packaging, installer build, annotated `engine-v*` / `app-v*` tags, and GitHub Release publication.

Use `cargo xtask version show|check|plan`, `cargo xtask version <engine|app|both> <patch|minor|major>`, or `cargo xtask version set <engine|app> <x.x.x>` instead of editing versions by hand. Keep semantic versions separate from Git provenance (`EngineStatus.engine_version` tracks `yivacy-engine`, `engine_commit` tracks Git metadata, and `artifacts/manifest.json` records both).

For manual local releases, commit release changes first and run `cargo xtask release <engine|app|both>` (requires a clean working tree, unused target tags, and Inno Setup 6 `ISCC.exe`).

## Validation and packaging

### Local checks & evaluation scope

- `cargo xtask check`: Runs formatting, clippy, dependency boundary checks, and `version check` across all three workspaces.
- `cargo xtask verify`: Runs `check` plus tests (including UI tests), packaged UI build, and harness fixtures.
- Semantic Bench (`tests/fixtures/semantic-regression.json`): Run when changing candidate recall, segmentation, decoding, scoring, ranking, correction, or abbreviation, and when changing the Bench itself. Use `semantic-calibration.json` for tuning. For behavior-preserving refactors and display/UI/TSF/IPC/packaging/doc/test changes, use focused checks or golden snapshots.

### Packaging & runtime resources

Run `cargo xtask package` once right before committing whenever pending changes touch shipped code or packaged runtime inputs (Rust/frontend source, shipped config, packaging scripts, icons, or packaged assets/manifests)—even if the user only asks to commit. Skip it for read-only, doc-only, or test-only tasks, and during intermediate edits, unless explicitly requested.

Run `cargo xtask installer` (requires Inno Setup 6 `ISCC.exe`) after `cargo xtask package` to compile `tools/packaging/yivacyime.iss` into `artifacts/YivacyIME-Setup-<app_version>.exe` whenever pending changes touch installer packaging scripts or when producing a distributable installer.

The staged runtime lives in `artifacts/` (never claim a build is complete from `target/` alone). Keep packaged UI and canonical `assets/` icons inside `artifacts/` (`assets/` is where TSF looks them up). Do not bundle dictionary sources; installation and recovery build the dictionary image from the data directory's sources.

## Commit messages

Follow the repository format `<type>(<scope>): <subject>` (omit `(<scope>)` for repo-wide changes; join multiple scopes with commas, e.g., `fix(tsf,winpipe,installer): ...`):

- **Types**: `feat`, `fix`, `refactor`, `perf`, `revert`, `docs`, `test`, `chore`.
- **Subject**: Concise English imperative mood, lowercase, no trailing period.
- **Release automation**: GitHub CI derives `ENGINE` and `APP` version bumps and release notes from Conventional Commits (`feat` -> `minor`; `fix`/`perf`/`refactor`/`revert` -> `patch`; `docs`/`test`/`chore` do not bump). Do not append manual `(app X.Y.Z)` or `(engine X.Y.Z)` suffixes on regular commits; reserve `chore(release): ...` for Release PR commits.
