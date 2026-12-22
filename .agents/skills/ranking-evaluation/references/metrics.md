# Semantic Bench metrics

- Whole-string mode inserts each typed chunk at once. `--incremental` inserts
  and refreshes one character at a time. Target refresh timings exclude replay
  preparation.
- `expected_rank` is the 1-based final snapshot rank. A match requires exact
  target text and consumption of every input character.
- `top1`, `top3`, `top5` and `recalled` count cases with successful replay and
  a matching rank. Divide by `total` for end-to-end rates. Use per-case results
  and `replay_passed` to diagnose the target after verified setup.
- `correct_commits` counts cases with every expected replay commit, the expected
  final default commit and an idle final session. Non-default targets (emoji,
  variants, extension candidates) can rank in the top-k without being the
  default commit.
- `pairs.both_top1` counts pairs whose two sides replay successfully and both
  rank their target first. `pair_slices` groups that count by scenario;
  `pairs.replay_passed` counts pairs with verified setup on both sides.
- Reports contain slices by `tag` (scenario) plus `domain_slices`,
  `mechanism_slices` (a case may count under several mechanisms) and
  `context_source_slices` (`none`, `session`, `host`, `provided`).
- `expected_marked_onnx` reports an ONNX marker on the matching candidate in
  the final snapshot. Compare per-case ranks in context-off and context-on
  reports to measure rank changes that survive final candidate filtering.
- `refresh_p95_ms` uses all measured target refreshes.
  `case_refresh_max_p95_ms` uses each measured case's slowest refresh.
- Prediction reports use `expected_rank` against the returned top-k list,
  `top1`/`top3`/`top5`/`recalled`, `mrr` (mean reciprocal rank, zero when
  missing), per-case `predictions`, `slices`, `domain_slices` and
  `mechanism_slices`. `predict_p95_ms` measures per-case prediction latency;
  `inputs` records SHA-256 for the cases, dictionary and resolved model files.
- Keep the baseline and candidate settings and hardware alongside the
  comparison. Use a release build to compare latency.

The default report contains per-case summaries and per-slice aggregates. Pass
`--trace build/refreshes.jsonl` for full candidate lists at each target refresh.
Trace serialization adds work to the run. Build with `benchmark-timings` to
diagnose individual ranking stages.
