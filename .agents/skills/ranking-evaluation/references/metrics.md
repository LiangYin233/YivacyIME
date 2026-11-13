# Evaluation metrics

What each number in a `--evaluate` report means, and which pairs must not be mixed. This file does not describe where the cases come from; that is [datasets.md](datasets.md).

## What one case measures

A case is one input code and one expected text. The evaluator loads the compiled dictionary image, inserts the code, refreshes candidates, and records the resulting snapshot.

- Whole-string mode: one `InsertText` plus one refresh, `refreshes = 1`.
- `--incremental`: one `InsertText` and one refresh per character, `refreshes = code.chars().count()`.

A hit requires the candidate text to equal `expected` **and** `candidate.consumed_code_len` to equal the number of characters in `code`. A candidate that shows the right text but has consumed only part of the input is not the answer to the query, so it does not count. This single rule explains most cases where "the word is right there" but `expected_rank` is null.

`expected_rank` is 1-based and refers to the final snapshot only. Intermediate refresh states are not scored.

## Top-level fields

| Field | Meaning |
| --- | --- |
| `dictionary_rows` | Entries loaded from the dictionary image. Confirm it matches the dictionary you meant to test |
| `pack_read_ms`, `index_build_ms`, `grammar_load_ms` | One-off startup costs, not typing latency |
| `grammar_enabled` | Whether `--gram` was supplied. Nothing more |
| `incremental` | Which refresh mode produced this report |
| `total` | Cases run |
| `top1`, `top3`, `top5` | Cases whose `expected_rank` is at most 1, 3, or 5 |
| `recalled` | Cases whose `expected_rank` is not null, at any depth |
| `correct_commits` | Cases where one `Commit` produced `expected`, i.e. the default selection was right |
| `refresh_count` | Total refreshes across all cases |
| `refresh_p50_ms`, `refresh_p95_ms`, `refresh_p99_ms`, `refresh_max_ms` | Distribution over every individual refresh |
| `stage_timings` | Per-stage breakdown, only present when built with `benchmark-timings` |
| `results` | Per-case records, each carrying its `tag` |

All of `top1`/`top3`/`top5`/`recalled`/`correct_commits` are counts. The report contains no rates.

## Per-case fields

`id`, `tag`, `code`, `expected`, `expected_rank`, `candidates`, `refreshes`, `elapsed_ms`, `refresh_max_ms`, `committed`.

`candidates` is the full snapshot list and is why reports are large. `committed` is the text produced by a single commit, or null.

## The two p95 values

They answer different questions and are not interchangeable:

- Report-level `refresh_p95_ms` is the p95 across *every individual refresh*. With `--incremental` that is thousands of samples, most of them short.
- Summary `refresh_max_p95_ms` is the p95 across *each query's slowest refresh*. It answers "how bad is a user's worst keystroke", which is the number that matters for perceived lag.

A change can lower the first while raising the second: more, cheaper refreshes with a heavier tail. Quote the one that matches the claim being made.

## Per-tag aggregation

The Rust report has none. Use:

```powershell
python tools/dev/summarize-decoder-evaluation.py build\eval-decoder-1000.json
```

It prints a JSON block and then a TSV table with the header `tag  queries  top1  top3  top5  recall  case-refresh-p95-ms`, plus a trailing line for the all-refresh distribution. `TOTAL` is the last data row.

Reading a tag table: a low `top1` with a high `recall` means the candidate exists but sits too low, which is a scoring or weighting problem. A low `recall` means the candidate was never produced, which is a segmentation, correction, or dictionary-coverage problem. Do not treat the two as one regression.

## Mode effects

`--incremental` changes `refresh_count` from `total` to the sum of characters across all codes, about 6484 for the 1000-case set. Because each refresh sees a shorter prefix, both accuracy-in-progress and latency differ from whole-string mode.

Reports from the two modes are not comparable. Record the mode with every number.

## Stage timings

`stage_timings` exists only when the binary is built with the `benchmark-timings` feature; the default release build omits it. Enabling it changes the binary, so latency from that build is not directly comparable with a production build. Use it to find which stage dominates, then measure again without it.

## What healthy looks like

A full-set baseline on this repository has landed in the neighbourhood of 65-70% `top1` and 96-98% `recalled` on a release build against the packaged dictionary. Treat that as an order-of-magnitude sanity check, not a target.

Two consequences worth remembering:

- `recalled` near 100% with a much lower `top1` is normal. It means the candidates exist but are ordered imperfectly, which is exactly what ranking work moves. Do not read it as a dictionary-coverage problem.
- Numbers move with hardware and with the dictionary image. Only ever compare a run against another run you did the same way, and quote both reports.
