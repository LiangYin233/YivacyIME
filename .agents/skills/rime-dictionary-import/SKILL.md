---
name: rime-dictionary-import
description: Import, validate, and compile Rime dictionary YAML files into ignored local YVP packs.
---

# Rime Dictionary Import

Use this skill when a Rime `*.dict.yaml` file or dictionary directory must become a Yivacy `.yvp` pack.

## Scope

- Rime YAML is a build-time input only; runtime loads the generated YVP pack.
- Keep third-party source files, licenses, manifests, and generated packs under `build/`, which is Git-ignored.
- Do not commit the source checkout or generated dictionary data. Commit only importer code, tests, documentation, or reusable tooling.
- Select a Yivacy profile explicitly. The importer must not infer a profile from dictionary rows or a Rime schema.

## Source handling

1. Clone or obtain the source into a temporary directory outside the repository.
2. Record repository URL, exact revision, selected files, license path, file sizes, and SHA-256 hashes in a local manifest.
3. Copy only the selected source files to a `build/` staging directory when reproducibility or later verification requires them.
4. Remove temporary checkouts after copying or compiling.
5. Before committing, verify `git status`, `git check-ignore`, and `git ls-files` for every source and pack path.

## Import procedure

```powershell
cargo run --offline --locked --package yivacy-cli -- dict check <source-or-directory> --profile pinyin
cargo run --offline --locked --package yivacy-cli -- dict import-rime <source-or-directory> --profile pinyin --out build/<name>.yvp
cargo run --offline --locked --package yivacy-cli -- pack verify build/<name>.yvp --profile pinyin
cargo run --offline --locked --package yivacy-cli -- pack verify build/<name>.yvp --source build/<name>.manifest.json
```

Use `--strict` for `dict check` when every diagnostic must fail validation. Use `--allow-invalid` only when the source is a mixed collection and the profile cannot represent every row; invalid rows are skipped and remain visible in diagnostics and the manifest error count.

## Parsing invariants

- Parse YAML metadata with the structured YAML parser; never parse YAML headers with regex.
- Honor the declared `columns` order. Support `text`, `code`, and optional `weight` in any order.
- Support tab-delimited rows and whitespace-delimited rows. For whitespace rows, preserve multi-token code fields by joining code tokens without spaces.
- Missing weight means zero. Invalid, negative, non-finite, or out-of-range weights are errors.
- Normalize code case through the selected profile, remove only field-separating whitespace, and reject characters outside the profile alphabet or the profile length limit.
- Merge duplicate `(code, text)` rows by maximum weight and report the merge without leaking full text in diagnostics.
- Preserve source line numbers, source hashes, importer version, normalization rules, and entry/error counts in the sidecar manifest.

## Verification and cleanup

- Run `cargo fmt --package yivacy-dict --package yivacy-cli -- --check`.
- Run `cargo test --offline --locked -p yivacy-dict -p yivacy-cli` and then the workspace test suite for shared changes.
- Verify the pack both by profile and against the exact manifest hash.
- Delete unnecessary contents of `build/`; normally retain only `.gitignore` unless a local pack is explicitly needed for manual runtime testing.
- Before commit, run `git diff --check` and confirm third-party source paths are ignored and untracked.
