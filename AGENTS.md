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

## Workspaces and version ownership

ENGINE and APP use independent `x.x.x` semantic versions:

| Group | Scope | Canonical version | Local release tag |
| --- | --- | --- | --- |
| ENGINE | `packages/engine`, its child crates, and `packages/server` | `packages/engine/Cargo.toml`: `workspace.package.version` | `engine-vX.Y.Z` |
| APP | `packages/shared`, `packages/tsf`, `tools`, and `packages/ui` | Root `Cargo.toml`: `workspace.package.version` | `app-vX.Y.Z` |

ENGINE has an independent Cargo workspace in `packages/engine/Cargo.toml`. All nine ENGINE members inherit its version with `version.workspace = true`; `packages/server` explicitly selects that workspace. Root workspace members inherit the APP version; the separate UI Cargo workspace, npm package and lockfile, and Tauri configuration also use APP. Local ENGINE dependencies use paths rather than repeating its semantic version.

Use `--manifest-path packages/engine/Cargo.toml --workspace` for ENGINE-wide Cargo commands. Its build output is under `packages/engine/target/`; APP output remains under `target/`, and UI output under `packages/ui/src-tauri/target/`. Repository-wide xtask checks and tests cover both APP and ENGINE workspaces.

## Validation

### Local checks

Use `cargo xtask version show` to read current versions and `cargo xtask version check` to check consistency. Both `cargo xtask check` and `cargo xtask package` include the version check. Use `cargo xtask verify` for the complete local checks and tests.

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

After completing a round of repository changes in one conversation, update the corresponding files under `artifacts/` before considering that round complete. This includes source code, Rust or frontend code, configuration, packaging scripts, icons, manifests, and documentation changes that affect the shipped product.

Do not rebuild `artifacts/` after every individual file edit. Finish the related edits and validation for the round first, then refresh the packaged output once.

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

It must finish successfully and replace `artifacts/yivacy-ui.exe`. Before finalizing the change, run the full `cargo xtask package` command so all packaged files and `artifacts/manifest.json` match the current source tree.

### TSF development

For TSF-only development, use the bridge helper first if needed, then run the full package command before committing:

```powershell
.\tools\dev\bridge.ps1
cargo xtask package
```

### Runtime resources

Keep the packaged UI and icon resources inside the staged runtime folder, with the icons in its `assets/` subdirectory, which is where the TSF bridge looks them up. The TSF registration icon and the Tauri application icon must come from the canonical assets under `assets/`.

## Releases

When the user requests a release, commit the release changes first, then run `cargo xtask release <engine|app|both>`. This command requires a clean working tree and unused target tags, runs validation and one complete package build, and creates local annotated tags after success. Verification and releases run through local xtask commands.
