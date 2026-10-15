---
name: rime-dictionary-import
description: Use the repository Rime import script to check supported Rime YAML and compile full-Pinyin YVP packs.
---

# Rime Dictionary Import

Use this skill when a Rime dictionary YAML file or a directory of YAML files needs to become a Yivacy `.yvp` pack.

## Scope

- Rime YAML is an import-time input; the runtime loads the compiled YVP pack.
- The parser and sidecar manifest generator are in `tools/yivacy-rime-import`. Use `tools/dev/import-rime.ps1` as the PowerShell entry point. Keep Rime YAML parsing out of `src/engine`.
- Use `build/` for local source staging and generated packs. `build/.gitignore` ignores its contents except the ignore file itself, but the importer accepts caller-selected paths and does not enforce that they are ignored.
- Do not commit third-party source checkouts or generated dictionary data. Commit reusable importer code, tests, documentation, or tooling as needed.
- Imported codes use the engine's full-Pinyin alphabet and length limit.

## Source handling

1. Obtain the source in a temporary directory outside the repository.
2. Keep acquisition provenance in a separate local note under `build/`: repository URL, exact revision, selected files, license path, and hashes. The generated sidecar records each selected file's basename, byte size, and SHA-256, but not repository or license provenance.
3. Copy only selected source files under `build/` if they need to be retained for reproducibility or later verification.
4. Remove temporary files created for this import after verification. Preserve pre-existing contents of `build/` that belong to other work.
5. Before committing, check `git status`, `git check-ignore`, and `git ls-files` for each source or pack path retained inside the repository.

## Import procedure

Run the script from the repository root. It accepts a single file or a directory. For a directory, it scans only immediate regular files ending in `.yaml` or `.yml`; it does not recurse. A single file is read as supplied, regardless of its extension.

```powershell
$source = 'C:\path\to\dictionary.dict.yaml'
$pack = 'build\my-dictionary.yvp'
.\tools\dev\import-rime.ps1 check $source -Strict
.\tools\dev\import-rime.ps1 import $source -OutputPack $pack
cargo run --offline --locked --package yivacy-cli -- pack verify $pack
cargo run --offline --locked --package yivacy-cli -- pack verify $pack --source 'build\my-dictionary.manifest.json'
```

`check` always fails on errors; `-Strict` also makes warnings fail. `import` currently refuses to write a pack when it finds any warning or error. Use `-AllowInvalid` only when intentionally proceeding despite diagnostics: it writes entries that parsed successfully, so errors may produce a partial dictionary while warnings alone can still yield all valid entries. Diagnostics are printed, and the sidecar records warning and error counts. The sidecar is written beside the pack using the `.manifest.json` extension, and its hash is embedded in the pack.

## Parsing behavior

- Parse YAML metadata with the structured YAML parser; do not parse headers with regex.
- Tab-delimited rows follow the declared `columns` order. The importer supports `text`, `code`, and optional `weight` columns in any order. An explicit `columns` value must be a sequence of unique strings naming supported fields; invalid definitions produce an error before rows are imported.
- Whitespace-delimited rows use positional heuristics: when `text` precedes `code`, the first token is text and remaining code tokens are joined with spaces; when `code` precedes `text`, the first token is code and remaining text tokens are joined with spaces. Spaces in a code field preserve syllable boundaries. A weight token is removed only when it parses successfully at the inferred position. Use tabs when weights are present and need reliable validation, or when the source does not match these layouts.
- An absent or empty weight means zero. For tab-delimited rows, non-empty weights must be finite and between zero and `i32::MAX`; accepted decimal values are rounded to an integer. A malformed whitespace-delimited weight may be absorbed into the inferred text or code fields instead of producing a weight error.
- The importer trims fields, normalizes code characters to lowercase, and does not apply NFC normalization. Spaces and apostrophes delimit source syllables. When every delimited component is a valid canonical full-Pinyin syllable, the sequence is retained as the authoritative reading. An unseparated valid single syllable is authoritative as one syllable. Other unseparated or custom codes receive one deterministic compatibility reading; that inferred split is not an exhaustive set of possible pronunciations.
- A YAML header may set `yivacy_code_kind: literal` for a file of custom shortcuts. Those codes are retained for literal lookup and are excluded from pinyin-reading search even when a shortcut happens to spell a valid syllable, such as `wa`. Codes outside the full-Pinyin alphabet or length limit are errors.
- Duplicate `(code, syllable sequence, text)` rows are merged by maximum weight and produce a warning. Different authoritative readings remain separate even when their flattened codes and text are identical. Diagnostic messages identify the source file and line but omit dictionary text.
- The sidecar records source basenames, sizes, and hashes; importer version; normalization and deduplication rules; and entry, warning, and error counts. Source line numbers are present in emitted diagnostics, not in the sidecar. The resulting Entries section v2 stores authoritative syllable arrays, literal codes as a null reading, and legacy-inferred rows without a reading field; section v1 remains readable with inferred compatibility readings.

## Verification

- When changing importer Rust code, run `cargo fmt --package yivacy-dict --package yivacy-rime-import --package yivacy-cli -- --check` and `cargo test --offline --locked -p yivacy-dict -p yivacy-rime-import -p yivacy-cli`. Run the workspace test suite for shared changes.
- Verify a generated pack with `pack verify`. Add `--source` to check the exact sidecar hash.
- Before committing, run `git diff --check` and confirm retained local source paths and packs are ignored and untracked.
