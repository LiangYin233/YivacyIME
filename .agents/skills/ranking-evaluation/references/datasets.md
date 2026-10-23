# Evaluation datasets

What each fixture is, how it was built, and what it may and may not be used to conclude. Metric definitions are in [metrics.md](metrics.md).

## The fixtures

| File | Cases | Role |
| --- | --- | --- |
| `decoder-1000.json` | 1000 | Regression set. Never used for tuning |
| `decoder-calibration-100.json` | 100 | Tuning set, disjoint from the regression set |
| `decoder-sentences.json` | 50 | Input material for the generator, not an entry point |
| `decoder-1000.metadata.json` | — | Provenance record for the two decoder sets |
| `golden.json` + `golden.expected.json` | 12 actions | Engine action script and expected snapshot; a different schema entirely |

`golden.json` is not an evaluation input. It feeds `golden_fixture_matches_final_snapshot_contract`, which compares six snapshot fields against `golden.expected.json`. Because that test is an ordinary `#[test]`, both `cargo test --workspace` and `cargo xtask verify` run it.

## Tag directories

Regression set, 1000 cases:

| Tag | Cases | Content |
| --- | --- | --- |
| `single-character-full` | 100 | One character, full pinyin |
| `full-pinyin-word` | 245 | Multi-character words |
| `pure-initials` | 200 | Initials only |
| `mixed-head-full` | 150 | Mixed, full reading at the head |
| `mixed-second-full` | 150 | Mixed, full reading at the second position |
| `mixed-boundaries-full` | 100 | Mixed across syllable boundaries |
| `authored-sentence` | 50 | Hand-written sentences, not lexicon-derived |
| `user-example` | 5 | Supplied user targets |

Calibration set, 100 cases: `calibration-single-character` 20, `calibration-full-pinyin` 30, `calibration-pure-initials` 15, `calibration-mixed-head-full` 15, `calibration-mixed-second-full` 15, `calibration-mixed-boundaries-full` 5.

The calibration set covers only 1-4 character inputs, with input codes at most 14 characters. It contains no sentences. Sentence behavior is observable only in the regression set.

## How the decoder sets were built

`tools/dev/prepare-decoder-1000.py` samples from a local pack, so the lexical rows measure recall and ranking for entries in that same pack:

> The generated lexical rows measure recall/ranking on entries sampled from the same pack under test. They are not a general estimate of user typing accuracy.

Construction, as recorded in the metadata:

- Selection frame per text length: keep the 5000 highest-weight unique `(text, pronunciation)` rows, then order by `sha256(seed | stratum identity)`.
- Eligibility: 1-4 Han characters, one non-empty authoritative syllable per character, distinct expected text and input code per generated query.
- Hard sizes: exactly 1000 test cases with globally unique codes, exactly 100 calibration cases, and exactly 50 rows in the sentence fixture.
- Output is written with `indent=2` and `newline="\n"`. The LF line ending is deliberate; changing it changes the file hash and breaks the recorded identity.

## Why the two sets cannot overlap

Disjointness is enforced by sets inside the generator, not by a flag. Calibration seeds its text and code sets from the completed test set, so no calibration row can repeat a test row, and there is no command-line switch to turn this off. Changing it requires editing the script.

The metadata records the result as `disjoint_expected_texts_from_test` and `disjoint_input_codes_from_test`, both true.

This is what makes the split meaningful: tuning against the regression set inflates its scores, and the inflation is invisible afterwards.

## Dataset identity

`decoder-1000.metadata.json` carries the values needed to decide whether two reports are comparable:

- Source pack file name, sha256, and `dictionary_rows` (846656).
- The selection frame and eligibility rules above.
- Per-set path, case count, sha256, and tag distribution.
- The disjointness declarations.

Before quoting a delta, check that the pack under test still produces the recorded `pack_sha256`. If it does not, the fixture no longer describes the same vocabulary and older reports are not a baseline.

The metadata also states the reporting rule directly:

> Lexicon-derived rows measure in-pack word recall and ranking; they are not a general user-accuracy estimate. The authored sentence and user-example strata must be reported separately. User targets are expected values only and are never added to the dictionary or filtered from evaluation.

## Regenerating a fixture

```powershell
python tools/dev/prepare-decoder-1000.py --pack <pack.yvp> --sentences tests/fixtures/decoder-sentences.json --out tests/fixtures/decoder-1000.json --calibration-out tests/fixtures/decoder-calibration-100.json --metadata tests/fixtures/decoder-1000.metadata.json
```

The output, calibration-out, and metadata paths are already the defaults; the explicit form exists to make the targets obvious. `--pack` has no useful default for this purpose, so always pass it.

Regeneration is a deliberate act, not a fix. It changes both fixtures and the metadata, invalidates every earlier report, and usually means the vocabulary moved under the benchmark. Do it when the pack changes on purpose, then treat the new files as a new baseline and say so.

Editing a fixture by hand is worse: the metadata hashes will no longer match, and nothing checks that until someone tries to reproduce a number.

## The optional wiki data line

`tools/dev/prepare-evaluation.py` builds a different, corpus-derived pair from a local Chinese Wikipedia XML shard. It splits by `page_id % 5` — calibration for 0, test for 1 through 4 — and writes `test.json`, `calibration.json`, and `metadata.json` into an output directory.

Its rows carry a `source` field, which the case schema ignores safely, and its readings come from `pypinyin` rather than manual review. No output of this script is checked in, so it is an alternative source to build deliberately, not a fixture that exists today.
