# Evaluation datasets

What each fixture is, how it was built, and what it may and may not be used to conclude. Metric definitions are in [metrics.md](metrics.md).

## The fixtures

| File | Cases | Role |
| --- | --- | --- |
| `decoder-1000.json` | 1000 | Regression set. Never used for tuning |
| `decoder-calibration-100.json` | 100 | Tuning set, disjoint from the regression set |
| `decoder-sentences.json` | 70 | Input material for the generator, not an entry point |
| `decoder-sentence-calibration.json` | 12 | Sentence tuning, disjoint from both decoder sets |
| `decoder-current-events.json` | 75 terms + 12 sources | Reviewed topical word inputs and news/hotpost attribution registry |
| `decoder-1000.metadata.json` | — | Provenance and hashes for all decoder inputs |
| `golden.json` + `golden.expected.json` | 12 actions | Engine action script and expected snapshot; a different schema entirely |

`golden.json` is not an evaluation input. It feeds `golden_fixture_matches_final_snapshot_contract`, which compares six snapshot fields against `golden.expected.json`. Because that test is an ordinary `#[test]`, both `cargo test --workspace` and `cargo xtask verify` run it.

## Tag directories

Regression set, 1000 cases, refreshed on 2026-10-24:

| Tag | Cases | Content |
| --- | --- | --- |
| `single-character-full` | 50 | One character, full pinyin |
| `full-pinyin-word` | 245 | Multi-character words from the dictionary |
| `pure-initials` | 195 | Initials only, from the dictionary |
| `mixed-head-full` | 145 | Mixed, full reading at the head, from the dictionary |
| `mixed-second-full` | 145 | Mixed, full reading at the second position, from the dictionary |
| `mixed-boundaries-full` | 95 | Mixed across syllable boundaries, from the dictionary |
| `news-*` / `hotpost-*` word tags | 50 | Five news and five hotpost terms per multi-character input form |
| `authored-sentence` | 20 | Repository-authored sentences |
| `news-sentence` / `hotpost-sentence` | 50 | Twenty-five independently worded topical prompts per source kind |
| `user-example` | 5 | Supplied user targets |

Calibration set, 100 cases: 75 lexicon-derived terms and 25 topical terms. Before separating news/hotpost tags, the input-form totals are: single-character 10, full-pinyin 34, pure-initials 17, mixed-head-full 17, mixed-second-full 16, mixed-boundaries-full 6. See the metadata for exact tag counts.

The independent regression and calibration inputs contain 60 single-character cases in total (50 + 10), within the user-specified maximum of 200. Rebalancing replaced 60 single-character slots with 40 multi-character terms and 20 topical sentence prompts while keeping the regression and word calibration totals at 1000 and 100.

The 100-case word calibration set covers only 1-4 character inputs and contains no sentences. Use the separate 12-case sentence calibration set to tune sentence behavior. It retains four authored prompts and includes four news and four hotpost prompts.

## How the decoder sets were built

`tools/dev/prepare-decoder-1000.py` samples from a local compiled dictionary image, so the lexical rows measure recall and ranking for entries in that same dictionary:

> The generated lexical rows measure recall/ranking on entries sampled from the same dictionary under test. They are not a general estimate of user typing accuracy.

Construction, as recorded in the metadata:

- Selection frame per text length: keep the 5000 highest-weight unique `(text, pronunciation)` rows, then order by `sha256(seed | stratum identity)`.
- Eligibility: 1-4 Han characters, one non-empty authoritative syllable per character, distinct expected text and input code per generated query.
- Reviewed topical terms fill fixed per-form and per-length quotas first; dictionary sampling fills the remaining slots. Topical terms and sentences are retained regardless of dictionary coverage. Their readings are manually reviewed and their `source` keys resolve against `decoder-current-events.json`.
- Hard sizes: exactly 1000 test cases with globally unique codes, exactly 100 calibration cases, and exactly 70 rows in the sentence fixture.
- Output is written with `indent=2` and `newline="\n"`. The LF line ending is deliberate; changing it changes the file hash and breaks the recorded identity.

## Why the two sets cannot overlap

Disjointness is enforced by sets inside the generator, not by a flag. All sentence, topical and user cases are reserved before sampling. Calibration seeds its text and code sets from the completed test set. The regression, word calibration and sentence calibration inputs share neither expected text nor input code. The 70-row sentence source is intentionally a subset of the regression set.

The metadata records the result as `disjoint_expected_texts_from_test` and `disjoint_input_codes_from_test`, both true.

This is what makes the split meaningful: tuning against the regression set inflates its scores, and the inflation is invisible afterwards.

## Dataset identity

`decoder-1000.metadata.json` carries the values needed to decide whether two reports are comparable:

- Source file name (`pack_file` in the 2026-10-24 metadata; `dictionary_file` on regeneration), hash (`pack_sha256` in the 2026-10-24 metadata; `source_digest` from `manifest.json` on regeneration), and `dictionary_rows` (`1066734` for the 2026-10-24 refresh).
- The selection frame and eligibility rules above.
- Per-set paths, case counts and sha256 values, decoder tag distributions, and the hash and date of the topical source registry.
- The disjointness declarations.

Before quoting a delta, verify the dictionary under test still matches the recorded hash (`pack_sha256` in the 2026-10-24 metadata, or `source_digest` on regeneration). If it does not, the fixture no longer describes the same vocabulary and older reports are not a baseline.

The metadata also states the reporting rule directly:

Lexicon-derived rows measure in-dictionary recall and ranking. Report news, hotpost, authored-sentence and user-example tags separately; their targets are not constrained to entries in the dictionary. The refresh establishes a new baseline and must not be compared with reports using earlier fixture hashes.

## Regenerating a fixture

```powershell
python tools/dev/prepare-decoder-1000.py --dictionary <dictionary.bin> --manifest <manifest.json> --sentences tests/fixtures/decoder-sentences.json --out tests/fixtures/decoder-1000.json --calibration-out tests/fixtures/decoder-calibration-100.json --metadata tests/fixtures/decoder-1000.metadata.json
```

The output, calibration-out, and metadata paths are already the defaults; the explicit form exists to make the targets obvious. `--dictionary` has no useful default for this purpose, so always pass it.

The generator reads the current compiled dictionary image (`build/dictionary.bin`) and records the manifest source digest. `--current-events` and `--sentence-calibration` default to the checked-in files named above. Edit reviewed word inputs in the topical registry and sentence inputs in their own fixtures, then regenerate the two decoder sets and metadata together.

Regeneration is a deliberate act, not a fix. It changes both fixtures and the metadata, invalidates every earlier report, and usually means the vocabulary moved under the benchmark. Do it when the dictionary changes on purpose, then treat the new files as a new baseline and say so.

Editing a fixture by hand is worse: the metadata hashes will no longer match, and nothing checks that until someone tries to reproduce a number.

## The optional wiki data line

`tools/dev/prepare-evaluation.py` builds a different, corpus-derived pair from a local Chinese Wikipedia XML shard. It splits by `page_id % 5` — calibration for 0, test for 1 through 4 — and writes `test.json`, `calibration.json`, and `metadata.json` into an output directory.

Its rows carry a `source` field, which the case schema ignores safely, and its readings come from `pypinyin` rather than manual review. No output of this script is checked in, so it is an alternative source to build deliberately, not a fixture that exists today.
