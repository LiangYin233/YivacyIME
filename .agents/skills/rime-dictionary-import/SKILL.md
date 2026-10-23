---
name: rime-dictionary-import
description: Use when importing, checking, or verifying a Rime dictionary for YivacyIME - a .dict.yaml file or a directory of them becoming a .yvp pack, a pre-import check, a failed or partial import, a warning that blocks packing, or a pack-to-manifest verification. Trigger on Rime, dict.yaml, 词库, 词典导入, import-rime.ps1, dict check, dict import-rime, --strict, --allow-invalid, pack verify --source, sidecar, manifest.json, "why did rows disappear", or "the pack has fewer entries than the source". Covers check-versus-import strictness, sidecar naming and hashing, source provenance and licensing, and the parser's column, delimiter, weight, deduplication, and literal-code rules.
---

# Rime Dictionary Import

Turning Rime YAML into a `.yvp` pack is easy to run and easy to misread. This skill is about deciding whether an import actually succeeded, and about keeping third-party sources out of the repository.

## Scope

- Rime YAML is an import-time input. The runtime loads only the compiled pack.
- The parser and the sidecar generator live in `tools/yivacy-rime-import`; `tools/dev/import-rime.ps1` is the entry point. Keep Rime YAML parsing out of `packages/engine`.
- Use `build/` for local staging and generated packs. The importer accepts any caller-selected path and does not check that the path is ignored.
- Do not commit third-party source checkouts or generated dictionary data. Importer code, tests, documentation, and tooling are fine to commit.

## Check before import

For a Rime input, `check` only runs the Rime checker when `-Strict` is present. Without it the command silently becomes a JSONL check:

```powershell
.\tools\dev\import-rime.ps1 check build\my-dictionary.dict.yaml -Strict
```

The mechanism is argument routing, not parser strictness. The CLI matches `dict check <file>` as a three-argument shape and sends it to the JSONL reader, so a YAML file is parsed as JSONL and the result is `dictionary input is malformed (4005)` with exit code 3. That message means the wrong reader ran, not that the dictionary is broken. Adding `-Strict` makes it a four-argument command, which falls through to the Rime path.

When the script is unavailable, the equivalent is:

```powershell
cargo run --offline --locked --package yivacy-cli -- dict check build\my-dictionary.dict.yaml --strict
```

A clean check prints `checked <n> candidate rows (warnings=<n>, errors=<n>)` and exits 0. With `-Strict`, any diagnostic at all, warnings included, fails the check.

## Import

```powershell
.\tools\dev\import-rime.ps1 import build\my-dictionary.dict.yaml -OutputPack build\my-dictionary.yvp
```

`import` judges the report with the strict setting, so **any** diagnostic, warnings included, refuses to write the pack. That is the designed behaviour, not a script failure: a dictionary that produced warnings is not silently accepted.

`-AllowInvalid` writes the rows that parsed. Errors drop their rows permanently; warnings usually keep theirs. Treat it as an escape hatch for a dictionary you are inspecting, never as a way to get past a warning you have not read.

The sidecar is written beside the pack with the pack's extension replaced, so `build\my-dictionary.yvp` gets `build\my-dictionary.manifest.json`. It is not `.yvp.manifest.json`.

## Verify

```powershell
cargo run --offline --locked --package yivacy-cli -- pack verify build\my-dictionary.yvp
cargo run --offline --locked --package yivacy-cli -- pack verify build\my-dictionary.yvp --source build\my-dictionary.manifest.json
```

`pack verify` decodes the container and prints `{"candidate_count":<n>}`. It fails with `pack verification failed: <name> (<code>)`, exit code 4 for I/O and 5 for a corrupt, unsupported, or invalid pack.

`--source` checks one thing: the SHA-256 of the sidecar's raw bytes against the hash embedded in the pack header. It does not parse the sidecar, so it does not verify `entry_count`, `warning_count`, or any other field. A pass means the pack was built from that exact sidecar, nothing more.

Do not expect the sidecar's `entry_count` to equal the number `pack verify` prints. Erased spellings such as `hm`, `m`, `n`, and `ng` are dropped when the pack is loaded, so the loaded count can be smaller than the parsed count. Compare by a difference you can explain, not with `=`.

## Parsing behavior

- Header metadata is parsed as structured YAML. Do not pre-validate it with regex; run the importer and read its diagnostics.
- Tab-delimited rows follow the declared `columns` order. Whitespace-delimited rows are inferred positionally, and a weight token is removed only when it parses where the inference expects it. Use tabs when weights matter.
- Codes end up as lowercase `a-z`, at most 64 characters. `ü` must be written `v`.

Open [references/parsing-rules.md](references/parsing-rules.md) when a row parses differently than expected, or before concluding that the importer is wrong.

## Gotchas

- `import-rime.ps1` resolves `-InputPath` and `-OutputPack` before it changes into the repository root, so relative paths are relative to **your current directory**, not to the repository.
- A directory input scans only the regular files directly inside it, matching `.yaml` and `.yml`. It does not recurse. A single file is read as given, whatever its extension.
- Diagnostics go to stderr as `<basename>:<line>: <Error|Warning>: <snake_case>`. They never contain dictionary text, so do not expect to see the offending entry in the message.
- The sidecar records each source file's basename, byte size, and SHA-256, but not the repository, revision, or license. Provenance has to be kept separately.

## Source handling and cleanup

1. Obtain the source in a temporary directory outside the repository.
2. Keep acquisition provenance in a separate local note under `build/`: repository URL, exact revision, selected files, license path, and hashes.
3. Copy only the selected source files under `build/` if they need to be retained for reproducibility. Remove the temporary files afterwards, and leave pre-existing `build/` contents that belong to other work alone.
4. Before committing, confirm every retained path is ignored and untracked.

## When changing importer code

Run `cargo fmt --package yivacy-dict --package yivacy-rime-import --package yivacy-cli -- --check` and `cargo test --offline --locked -p yivacy-dict -p yivacy-rime-import -p yivacy-cli`. Run the workspace suite for shared changes. Then run `git diff --check`.
