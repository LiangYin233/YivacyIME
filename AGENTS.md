# YivacyIME Agent Instructions

## Read-only by default

Do not modify code, configuration, documentation, tests, or packaged files when the user is asking a question, requesting an explanation, or explicitly asking for investigation, research, or an audit. Those requests are read-only: inspect and report, then stop.

Only edit files when the user explicitly asks to modify, implement, fix, add, remove, or execute a change (修改、实施、执行、修复、添加、删除). If the intent is ambiguous, finish the read-only analysis and ask whether to make the change.

## No speculative compatibility or defensive code

Unless the user explicitly asks for it, do not add compatibility layers, legacy or migration shims, fallback paths, or defensive guards for inputs and states the current code cannot produce. Implement the requested behavior directly and keep the change to what was asked. If a real caller, stored format, or platform constraint genuinely requires handling, report it and ask before writing that code.

## Required artifact refresh

After completing a round of repository changes in one conversation, update the corresponding files under `artifacts/` before considering that round complete. This includes source code, Rust or frontend code, configuration, packaging scripts, icons, manifests, and documentation changes that affect the shipped product.

Do not rebuild `artifacts/` after every individual file edit. Finish the related edits and validation for the round first, then refresh the packaged output once.

```powershell
cargo xtask package
```

This rebuilds the engine server (`yivacy-server` plus the engine library `yivacy-engine` it links), TSF bridge, `yivacy-ui`, CLI, installer, and packaged icons, then stages the complete runtime in `artifacts/`.

For an iteration that changes only the candidate UI, the development staging command may be used while working:

```powershell
.\tools\dev\ui.ps1 -Build
```

It must finish successfully and replace `artifacts/yivacy-ui.exe`. Before finalizing the change, run the full `cargo xtask package` command so all packaged files and `artifacts/manifest.json` match the current source tree.

For TSF-only development, use the bridge helper first if needed, then run the full package command before committing:

```powershell
.\tools\dev\bridge.ps1
cargo xtask package
```

Do not claim that a build is complete when only a file under `target/` was rebuilt. The runtime is loaded from `artifacts/`.

## Verification

After refreshing artifacts:

1. Check that the expected files exist in `artifacts/`.
2. Check `artifacts/manifest.json` and confirm its hashes and `git_dirty` state reflect the current build.
3. For icon changes, compare the packaged icon files with the source assets and verify that the rebuilt `yivacy-ui.exe` embeds the intended icon.
4. Run the relevant tests and checks, at minimum the focused package tests for the changed component. `cargo xtask check-boundaries` must pass: the engine server links only `yivacy-ipc`, `yivacy-engine`, and `yivacy-host`, every crate below `yivacy-engine` stays internal to `src/engine`, and the engine library stays platform-neutral.
5. Check `git status` before committing. Generated files under `artifacts/` are normally ignored, but the packaged output must still be refreshed locally.

## Runtime resources

Keep the packaged UI and icon resources inside the staged runtime folder, with the icons in its `assets/` subdirectory, which is where the TSF bridge looks them up. The TSF registration icon and the Tauri application icon must come from the canonical assets under `assets/`.

## Rust unit test organization

Keep unit tests in the source directory rather than creating a child directory that contains only `tests.rs`. When sibling modules have separate unit test suites, consolidate them into that directory's single `tests.rs` and give each owning module a named macro arm. Each module's `#[cfg(test)] mod tests` should include the shared file and expand its own arm, so the suite remains in the owning module's scope and can access its private implementation. Keep each suite grouped by its owning module.

## Version and packaging boundaries

Do not bump the version number of a format, protocol, or similar artifact unless the user explicitly asks for the version change. If the implementation is upgraded but no version change was requested, keep the existing version value and do not add migration or compatibility code for the previous layout.

When the user only asks to commit code (提交代码), do not run `cargo xtask package`. Commit the existing changes as-is and leave `artifacts/` untouched; packaging is a separate action that must be explicitly requested. This exception overrides the general artifact-refresh requirement for commit-only requests.

