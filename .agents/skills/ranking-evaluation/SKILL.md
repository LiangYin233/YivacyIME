---
name: ranking-evaluation
description: Use when changing, tuning, or reviewing anything that affects candidate ranking, scoring, segmentation, correction, or abbreviation, and before claiming such a change improves quality or does not regress it. Also use when measuring top1, top3, top5, recall, or refresh latency for a compiled dictionary image, when comparing two evaluation reports, or when deciding which of decoder-1000, decoder-calibration-100, the golden snapshot fixture, and the index benchmark actually answers the question. Triggers on ranking, sort order, candidate order, top1, recall, p95, decoder-1000, calibration, evaluation report, dictionary image evaluation.
---

# Ranking Evaluation

This skill answers one question: did candidate ranking get better, worse, or neither, and is the number trustworthy. There is one entry point, a fixed set of datasets, and several plausible ways to read a result that are wrong. A comparison you cannot defend is worse than no comparison.

## Pick the right check

| Question | Use | Entry point |
| --- | --- | --- |
| Did ranking regress? | `decoder-1000.json`, all 1000 cases | `yivacy-harness --evaluate` |
| Which way is a change moving, quickly? | `decoder-calibration-100.json` | same |
| Tune sentence behavior | `decoder-sentence-calibration.json`, 12 cases | same |
| Did the action and snapshot contract change? | `golden.json` | `cargo xtask test-core --golden` |
| Index build or single-lookup cost | synthetic dictionary | `cargo xtask benchmark --sizes 100k,500k,1m` |
| Which stage is slow? | same evaluation, stage timings | build with `--features benchmark-timings` |

The first two rows measure quality. The last three measure performance or contract. None substitutes for another: a faster index does not mean better ordering, and a passing snapshot does not mean ranking did not regress.

## Run a decoder evaluation

Run from the repository root, with a release build. The dev profile is far slower and its latency numbers mean nothing.

```powershell
$dictionary = 'build\dictionary.bin'   # cargo xtask build-dictionary --source assets\dictionary --out build\dictionary.bin
cargo build --release --offline --locked -p yivacy-harness

.\target\release\yivacy-harness.exe --evaluate tests/fixtures/decoder-calibration-100.json --dictionary $dictionary --report build\eval-calibration.json --incremental
.\target\release\yivacy-harness.exe --evaluate tests/fixtures/decoder-1000.json --dictionary $dictionary --report build\eval-decoder-1000.json --incremental

python tools/dev/summarize-decoder-evaluation.py build\eval-decoder-1000.json
```

Under bash, use `target/release/yivacy-harness` and `python3`.

Cost on a release build, with `--incremental`: the calibration set takes roughly half a minute, and the full 1000-case set takes several minutes because it produces thousands of refreshes. Treat this as "should I wait", never as a performance measurement.

Exit codes: `0` success, `2` argument error (the usage line is printed verbatim), `3` the evaluation itself failed, `10` the report could not be serialized or written. On a non-zero exit, read the first stderr line and fix the cause. Rerunning the same command does not change the outcome.

With `--report` the tool writes the JSON and prints one summary line. Without it, the entire report goes to stdout, including every case's full candidate list. Always write it to `build/`.

Baseline and candidate runs must use the same refresh mode. `--incremental` and whole-string runs are different measurements.

## Read the numbers

- `expected_rank` is the 1-based position in the final candidate list, and it counts only when the text matches and `consumed_code_len` equals the input code length. A candidate that matches the text while consuming part of the code is not a hit.
- `top1`, `top3`, `top5`, `recalled`, and `correct_commits` are counts, not rates. Divide by `total`, or read the summary script, which prints both.
- `correct_commits` commits once and compares, so it measures the default selection. It is not the same number as `top1`.
- The report's `refresh_p95_ms` and the summary's `refresh_max_p95_ms` are different statistics, not two spellings of one.
- The Rust report has no per-tag aggregation. Per-tag numbers exist only in `tools/dev/summarize-decoder-evaluation.py`.

Open [references/metrics.md](references/metrics.md) for the full field list and the exact definitions.

## Interpretation boundaries

- Rows sampled from the dictionary under test measure in-dictionary recall and ranking. They are not an estimate of how accurately users type. The checked-in 2026-10-24 metadata states it directly: "Lexicon-derived rows measure in-pack word recall and ranking; they are not a general user-accuracy estimate."
- News, hotpost, `authored-sentence`, and `user-example` tags are reported separately because they are not sampled from the lexicon. Folding them into the total hides what each stratum measures.
- Two numbers are comparable only when the dictionary sha256, the fixture sha256, and the refresh mode all match. If any of the three differs, the delta is neither a regression nor an improvement.
- One run is not a conclusion. A conclusion is a delta against a baseline you can name.
- Do not introduce a pass threshold. The repository defines no baseline gate, and a number invented in a skill becomes a rule nobody chose.

## Gotchas

- There is no `cargo xtask evaluate`. The only entry point is the `yivacy-harness` binary from the `yivacy-harness` package.
- The cases file must be the argument immediately after `--evaluate`. Putting a flag there makes the parser read it as the cases path, and the command fails with the usage line instead of a useful message.
- Never tune on `decoder-1000.json`; it is the regression set. Tune on `decoder-calibration-100.json`, which shares no expected text and no input code with it.
- The word calibration set covers 1-4 character inputs and contains no sentences. Use the disjoint sentence calibration fixture to tune sentence behavior.
- `--incremental` refreshes once per character: 1000 cases produce about 6484 refreshes instead of 1000, and the latency distribution changes with it.
- A different dictionary image means a different score. A report is only interpretable next to the image it came from.
- `cargo xtask benchmark` builds synthetic dictionaries and times index construction and one lookup. Its `lookup_us` swings by more than an order of magnitude between runs and says nothing about ranking quality.
- `cargo xtask verify` runs unit and integration tests. Ranking quality and fixture hashes are checked separately with the evaluation commands below.

## Datasets

| File | Cases | Use |
| --- | --- | --- |
| `tests/fixtures/decoder-1000.json` | 1000 | Regression; exact tag distribution is recorded in metadata |
| `tests/fixtures/decoder-calibration-100.json` | 100 | Tuning; disjoint from the test set by text and by code |
| `tests/fixtures/decoder-sentence-calibration.json` | 12 | Sentence tuning; disjoint from both word fixtures |
| `tests/fixtures/decoder-current-events.json` | 75 terms + 12 sources | Reviewed news/hotpost generator input and source registry |
| `tests/fixtures/golden.json` | 12 actions | Snapshot contract, not an evaluation input |
| `tests/fixtures/decoder-sentences.json` | 70 | Source material for the generator, not an entry point |

Open [references/datasets.md](references/datasets.md) before regenerating a fixture, or when a tag count looks wrong.

## Report what you ran

Alongside any number, state: the dictionary path and its sha256, the fixture path and its sha256, whether `--incremental` was used, whether `--gram` was passed, and the path of the baseline report. Without these the number cannot be reproduced or compared, and it should not be quoted.

```powershell
Get-FileHash build\dictionary.bin -Algorithm SHA256
```

Reports belong in `build/`, which is not committed. A number in a commit message or a review comment is only as good as the report it came from, and that report is local.

## Out of scope

- Ranking parameters are not exposed as flags; the evaluator runs the engine's default configuration.
- Do not weaken `golden.json` or its idle-snapshot assertions in `yivacy-harness` just to make a test pass. It is a contract snapshot.
- Real keystrokes through the TSF host or the candidate window are a different path, not covered here.
