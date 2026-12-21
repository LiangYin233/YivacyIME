# YivacyIME Agent Instructions

## Scope

- For questions, explanations, investigations, research, and audits, inspect and report only. Edit files only when the user explicitly requests a change. If intent is unclear, ask after the read-only analysis.
- Creating, editing, renaming, or deleting any `README` or `README.*` requires explicit permission for that file, including during refactors and documentation updates.

## Implementation

- Implement the requested behavior directly. Avoid unrequested compatibility layers, migration shims, fallbacks, and guards for unreachable states. If a caller, stored format, or platform requires one, report it and ask first.
- Keep format, protocol, and artifact versions unchanged unless explicitly requested.
- Share one `tests.rs` per Rust source directory. Define a named `yivacy_tests!` arm per module and invoke it from that module's `#[cfg(test)] mod tests`.

## State and concurrency

- Publish writes through `DataRoot::transaction` using its process-local lock. Do not add a cross-process data-root lock. Use `DataRoot::stage_resource` for unreferenced staging directories beside the data root.
- Replace documents atomically. Publish resource directories before adding references and remove references before deleting directories.
- Use only the session mutexes `Local\YivacyIME-EngineServer`, `Local\YivacyIME-UI`, `Local\YivacyIME-Settings`, and `Local\YivacyIME-Runtime`. Keep `ENGINE_PIPE_NAME` fixed and use `FILE_FLAG_FIRST_PIPE_INSTANCE`.
- Keep a single settings process as the sole entry point for settings commands. Keep the shell `inert` during engine restarts and dictionary or model removal. Recovery replaces the app and disables its controls during restoration.

### Accepted conditions

Revisit these only if the underlying assumptions change.

- Data is per user. Mutexes are per session. Concurrent installers and keystrokes during deployment before profile activation are accepted. UI maintenance runs before singleton acquisition.
- The first transaction sweeps dead-PID staging directories. PID reuse can delay cleanup. Failed Octagram cleanup can leave unreferenced `import-*` directories.
- Settings writes while the engine is paused never touch `user.db`. Recovery and normal settings updates cannot overlap.
- Engines load configuration at startup and project it in memory. TSF can start an engine on demand during a paused settings write without a lease.

## Dictionaries

- Merge all `dictionary/*.dict.yaml` sources without per-dictionary enable flags. Replace `dictionary/build/dictionary.bin` before `manifest.json`. The engine maps only the image.
- Keep YAML parsing in `yivacy_dict::importer` behind the `compiler` feature in production. The UI and xtask enable it. Build the Windows server separately from xtask to exclude the compiler.
- Exclude dictionary sources from packages. Installation and recovery build the image from the user's data directory.

## Workspaces and versions

- Use `--manifest-path engine/Cargo.toml --workspace` for ENGINE-wide Cargo commands. ENGINE members inherit `version.workspace = true` and use path dependencies.
- Synchronize `[workspace.lints]` across `Cargo.toml`, `engine/Cargo.toml`, and `app/ui/src-tauri/Cargo.toml`.
- Keep project versions at `0.0.0` in tracked Cargo, npm, and Tauri manifests and lockfiles. Use `cargo xtask version check` to verify and `cargo xtask version set 0.0.0` to resynchronize.
- GitHub CI injects `YYYY.MM.DD-<sha>` at build time and publishes releases. For a custom local build, set `YIVACY_BUILD_VERSION` and run `cargo xtask release` with Inno Setup 6 installed.

## Validation and packaging

- `cargo xtask check` checks formatting, Clippy, dependency boundaries, and versions. `cargo xtask verify` adds tests, the packaged UI build, and harness fixtures.
- Run Semantic Bench (`tests/fixtures/semantic-regression.json`) for changes to recall, segmentation, decoding, scoring, ranking, correction, abbreviation, or the benchmark itself. Tune with `semantic-calibration.json`. Use focused checks or golden snapshots for behavior-preserving refactors and display, UI, TSF, IPC, packaging, documentation, or test changes.
- Run `cargo xtask package` once immediately before committing changes to shipped code, configuration, packaging scripts, icons, assets, or runtime manifests, including commit-only requests. Skip packaging for intermediate edits and read-only, documentation-only, or test-only tasks unless requested.
- Run `cargo xtask installer` after packaging when installer scripts change or a distributable installer is requested. It requires Inno Setup 6 `ISCC.exe`.
- Verify the staged runtime in `artifacts/`, including the packaged UI and the TSF icons in `artifacts/assets/`. A build in `target/` alone is insufficient.

## Commits

Use `<type>(<scope>): <subject>`. Separate scopes with commas and omit the scope for repository-wide changes. Use `feat`, `fix`, `refactor`, `perf`, `revert`, `docs`, `test`, or `chore`. Write a concise lowercase English imperative without a trailing period or version suffix.
