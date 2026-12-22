---
name: ranking-evaluation
description: Measure candidate ranking, recall, segmentation, correction, abbreviation, contextual reranking, next prediction and refresh latency. Use for Semantic Bench, top1/top3/top5, calibration, report comparison, dictionary image evaluation, and choosing between semantic regression, golden snapshots and index benchmarks.
---

# Ranking evaluation

| Question | Check |
| --- | --- |
| Did input quality change? | `tests/fixtures/semantic-regression.json` and `tests/fixtures/prediction-regression.json` |
| Which setting should we tune? | `tests/fixtures/semantic-calibration.json` and `tests/fixtures/prediction-calibration.json` |
| Did the prediction interface change? | `--evaluate-prediction tests/fixtures/prediction-regression.json` |
| Did the engine's action and snapshot contract change? | `cargo xtask test-core --golden` |
| How much does index construction or a single lookup cost? | `cargo xtask benchmark --sizes 100k,500k,1m` |
| Which engine stage is slow? | Bench build with `benchmark-timings` |

Run from the repository root using a release build. If you need a dictionary image,
run `cargo xtask build-dictionary --source "<dictionary-source>" --out build`
with a Rime dictionary file or directory suitable for the benchmark; the image is
written to `build/dictionary.bin`. The bundled fixture is only for smoke tests.

```powershell
cargo build --release --offline --locked -p yivacy-harness
$benchArgs = @('--evaluate', 'tests/fixtures/semantic-regression.json', '--dictionary', 'build/dictionary.bin', '--incremental')
$modelArgs = @('--reranker', 'assets/reranker', '--ort-dylib', 'artifacts/onnxruntime.dll')
.\target\release\yivacy-harness.exe @benchArgs --report build/semantic-base.json
.\target\release\yivacy-harness.exe @benchArgs @modelArgs --reranker-context false --report build/semantic-context-off.json
.\target\release\yivacy-harness.exe @benchArgs @modelArgs --reranker-context true --report build/semantic-context-on.json
.\target\release\yivacy-harness.exe --evaluate-prediction tests/fixtures/prediction-regression.json --dictionary build/dictionary.bin @modelArgs --report build/prediction-model.json
```

The composition fixture covers no-context and context-aware single characters,
words, short sentences and long sentences, counterfactual context pairs, host
context, variants, sessions, personalization, extension modes and prediction
cases. Use the ONNX Runtime DLL from the staged runtime or pass its explicit path.
Under Bash, use `target/release/yivacy-harness` with the corresponding runtime
library. For grammar experiments, pass the same `--gram FILE` to each run unless
the grammar is the experimental variable. Extension time cases use a fixed
evaluation clock (2026-12-22 10:30:00 +08:00). Keep the same dictionary, fixture,
refresh mode and model settings except for the variable under test.

See [datasets](references/datasets.md) for authoring and [metrics](references/metrics.md)
for scoring. Author or replace cases one session at a time through
`python tools/dev/candidate-bench.py` (`next`, `submit`, `status`, `build`).
Cite the baseline report, engine revision and working-tree changes. Record the
fixture and dictionary paths and hashes from the reports, refresh mode, grammar
and reranker configuration. Use the calibration split for tuning and the fixed
regression split to measure the result. Keep reports in `build/`.
