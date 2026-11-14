# YivacyIME Agent Instructions

## Task scope and permissions

### Read-only requests

Do not modify code, configuration, documentation, tests, or packaged files when the user is asking a question, requesting an explanation, or explicitly asking for investigation, research, or an audit. Those requests are read-only: inspect and report, then stop.

Only edit files when the user explicitly asks to modify, implement, fix, add, remove, or execute a change (修改、实施、执行、修复、添加、删除). If the intent is ambiguous, finish the read-only analysis and ask whether to make the change.

### README changes

Do not create, modify, rename, or delete any `README` or `README.*` file without explicit user permission for that README change. General requests to implement, fix, refactor, clean up, or update documentation do not grant permission to change README files. If a README change is necessary, ask first.

## Implementation conventions

### Direct implementation

Unless the user explicitly asks for it, do not add compatibility layers, legacy or migration shims, fallback paths, or defensive guards for inputs and states the current code cannot produce. Implement the requested behavior directly and keep the change to what was asked. If a real caller, stored format, or platform constraint genuinely requires handling, report it and ask before writing that code.

### Rust unit tests

Keep unit tests in the source directory rather than creating a child directory that contains only `tests.rs`. When sibling modules have separate unit test suites, consolidate them into that directory's single `tests.rs` and give each owning module a named macro arm. Each module's `#[cfg(test)] mod tests` should include the shared file and expand its own arm, so the suite remains in the owning module's scope and can access its private implementation. Keep each suite grouped by its owning module.

### Format and protocol versions

Do not bump the version number of a format, protocol, or similar artifact unless the user explicitly asks for the version change. If the implementation is upgraded but no version change was requested, keep the existing version value and do not add migration or compatibility code for the previous layout.

## Concurrency and locking

### Ownership model

One writer per process. `DataRoot::transaction` returns a process-local write token that holds the writer lock, and every mutation of published state passes through it; `DataRoot::stage_resource` writes only into a private staging directory that no configuration references. Writers in different processes are not mutually excluded, and the data root has no file lock; do not reintroduce one.

Instance exclusivity uses named kernel mutexes only: `Local\YivacyIME-EngineServer` (one engine per session), `Local\YivacyIME-UI` (one settings window, also probed by TSF), and `Local\YivacyIME-Runtime` (one TSF host launches the engine). The engine pipe always uses `ENGINE_PIPE_NAME` with `FILE_FLAG_FIRST_PIPE_INSTANCE`; there is no configurable endpoint.

Crash consistency comes from atomic single-document replacement and a fixed write order: publish a resource directory before referencing it, remove the reference before deleting the directory. An unreferenced `import-*` directory is acceptable and is never cleaned up. Staging directories sit next to the data root and hold only unpublished bytes; the first transaction of a process removes the ones whose owning process is gone.

Dictionaries are flat `dictionary/*.dict.yaml` sources merged into one `dictionary/build/dictionary.bin` plus `manifest.json`; every source in the directory contributes, and there is no per-dictionary enable flag. The builder replaces the image first and the manifest second, and the engine maps only the image. YAML parsing stays in `tools/yivacy-rime-import`: the settings window and installer run it through the CLI or the compiler before publishing, so the engine never parses YAML.

The settings window is the only command entry. It is single-instance, and lifecycle operations mark the shell `inert` until they settle: engine restart, dictionary removal, and model removal. Recovery renders instead of the settings app and disables its own controls.

### Accepted assumptions

Do not report the following as missing concurrency protection:

- One user per data root. Data directories are per-user, so sessions never share one; kernel mutexes are session-scoped.
- The CLI does not coordinate. It probes the engine pipe and fails when an engine answers; a probe that races with engine startup is acceptable.
- The installer needs no lease; it terminates the UI and server processes before writing.
- Staging directories carry their owner's process id, and a recycled id reads as a live owner. That only delays a sweep; it never removes an active stage.
- Nobody reopens the settings window while the installer runs.
- Paused settings writes touch configuration and resource directories only, never `user.db`.
- `settings_update` and `settings_restore_config` cannot overlap; the recovery page replaces the settings app when configuration fails to load.
- Engine processes read configuration only at startup and keep an in-memory projection afterwards.

### Known exposure

These windows follow from the accepted assumptions and are triaged rather than fixed. Do not file them as regressions when reviewing unrelated changes; report them only if the assumptions change:

- Two installers can run at once; nothing serializes them.
- TSF starts the engine on demand, so a keystroke during an install or a paused settings write can still start one; engine startup is not gated by a lease.

## Workspaces and version ownership

ENGINE and APP use independent `x.x.x` semantic versions:

| Group | Scope | Canonical version | Local release tag |
| --- | --- | --- | --- |
| ENGINE | `packages/engine`, its child crates, and `packages/server` | `packages/engine/Cargo.toml`: `workspace.package.version` | `engine-vX.Y.Z` |
| APP | `packages/shared`, `packages/tsf`, `tools`, and `packages/ui` | Root `Cargo.toml`: `workspace.package.version` | `app-vX.Y.Z` |

ENGINE has an independent Cargo workspace in `packages/engine/Cargo.toml`. All nine ENGINE members inherit its version with `version.workspace = true`; `packages/server` explicitly selects that workspace. Root workspace members inherit the APP version; the separate UI Cargo workspace, npm package and lockfile, and Tauri configuration also use APP. Local ENGINE dependencies use paths rather than repeating its semantic version.

The UI workspace repeats `[workspace.lints]` from the root manifest: a Cargo workspace cannot inherit another workspace's lint table, so a lint added to one manifest belongs in all three.

Use `--manifest-path packages/engine/Cargo.toml --workspace` for ENGINE-wide Cargo commands. Its build output is under `packages/engine/target/`; APP output remains under `target/`, and UI output under `packages/ui/src-tauri/target/`. Repository-wide xtask checks cover the APP and ENGINE workspaces together and the UI workspace on its own; the UI tests run during `verify`.

## Validation

### Local checks

Use `cargo xtask version show` to read current versions and `cargo xtask version check` to check consistency. Both `cargo xtask check` and `cargo xtask package` include the version check. `cargo xtask check` runs formatting, clippy, and the dependency boundaries for all three workspaces; `cargo xtask verify` adds the tests, the packaged UI build, and the harness fixtures.

### Decoder evaluation scope

Run `decoder-1000` only for changes to engine algorithms, such as candidate recall, segmentation, decoding, scoring, ranking, correction, or abbreviation. Editing files in the ENGINE workspace alone does not qualify as an algorithm change.

For changes that leave engine algorithms unchanged, do not run `decoder-1000`. This includes behavior-preserving refactors, commit lifecycle cleanup, candidate metadata representation, display, UI, TSF, IPC, packaging, documentation, and tests. Validate the affected behavior with focused unit tests, integration tests, or golden snapshots instead.

## Software versions

### Version increments

For implementation tasks, autonomously assess the completed changes and update the affected ENGINE and/or APP version before committing or handing off the result. Do not wait for a separate version-bump request. Use a patch increment for fixes and internal refactors, and a minor increment for backward-compatible features. Never increase the Major version of ENGINE or APP without the user's explicit confirmation; a breaking change alone does not authorize a Major increase. Honor any version or increment explicitly specified by the user.

Bump each affected group once per coherent task, after the implementation is settled; do not bump again for intermediate edits, tests, builds, or packaging. Documentation-only, test-only, and commit-only tasks keep current versions unless the user requests a bump.

### Version updates

Use `cargo xtask version <engine|app|both> <patch|minor|major>` to synchronize workspace versions, explicit internal dependency constraints, and all three Cargo lockfiles (APP, ENGINE, and UI). Use `cargo xtask version set <engine|app> <x.x.x>` for an explicitly requested exact version correction. Updating one group keeps the other group's version unchanged. Do not update version fields independently by hand.

### Build provenance

`EngineStatus.engine_version` comes from `yivacy-engine`'s package version; `engine_commit` is build provenance. Keep Git hashes separate from semantic versions. The packaged `artifacts/manifest.json` records `app_version`, `engine_version`, and Git build metadata.

## Packaging and runtime resources

### Commit-only requests

When the user only asks to commit code (提交代码), do not run `cargo xtask package`. Commit the existing changes as-is and leave `artifacts/` untouched; packaging is a separate action that must be explicitly requested. This exception overrides the general artifact-refresh requirement for commit-only requests.

### Required artifact refresh

Run `cargo xtask package` only when a task has made effective changes to shipped code or packaged runtime inputs (Rust or frontend source code, shipped configuration, packaging scripts, icons, or packaged assets and manifests) and is about to commit those changes, unless the user explicitly requests packaging.

Do not run `cargo xtask package` when no effective shipped-code change was made (such as read-only, documentation-only, test-only, or commit-only tasks), during intermediate edits before committing, or after every individual file edit. Finish the related edits and validation first, then refresh the packaged output once right before committing.

```powershell
cargo xtask package
```

This rebuilds the engine server (`yivacy-server` plus the engine library `yivacy-engine` it links), TSF bridge, `yivacy-ui`, CLI, installer, and packaged icons, then stages the complete runtime in `artifacts/`.

Do not claim that a build is complete when only a file under `target/` was rebuilt. The runtime is loaded from `artifacts/`.

### Candidate UI development

For an iteration that changes only the candidate UI, the development staging command may be used while working:

```powershell
.\tools\dev\ui.ps1 -Build
```

It must finish successfully and replace `artifacts/yivacy-ui.exe`. Before committing the change, run the full `cargo xtask package` command so all packaged files and `artifacts/manifest.json` match the current source tree.

### TSF development

For TSF-only development, use the bridge helper first if needed, then run the full package command before committing:

```powershell
.\tools\dev\bridge.ps1
cargo xtask package
```

### Runtime resources

Keep the packaged UI and icon resources inside the staged runtime folder, with the icons in its `assets/` subdirectory, which is where the TSF bridge looks them up. The TSF registration icon and the Tauri application icon must come from the canonical assets under `assets/`. The packaged dictionary is `assets/dictionary/yivacyime.dict.yaml` plus that directory's `LICENSES`; installation and recovery compile the YAML into the data root's `dictionary/build/` rather than shipping a compiled image.

## Releases

When the user requests a release, commit the release changes first, then run `cargo xtask release <engine|app|both>`. This command requires a clean working tree and unused target tags, runs validation and one complete package build, and creates local annotated tags after success. Verification and releases run through local xtask commands.
