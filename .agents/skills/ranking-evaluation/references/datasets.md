# Semantic Bench datasets

| Fixture | Cases | Purpose |
| --- | ---: | --- |
| `tests/fixtures/semantic-regression.json` | 3,704 | Fixed composition regression |
| `tests/fixtures/semantic-calibration.json` | 926 | Independent composition tuning |
| `tests/fixtures/prediction-regression.json` | 320 | Fixed `predict_next` regression |
| `tests/fixtures/prediction-calibration.json` | 80 | Independent prediction tuning |
| `tests/fixtures/golden.json` | 12 actions | Engine action and snapshot contract |

The fixtures are generated from `tools/dev/candidate-bench-sessions.jsonl`, where
every record is authored as a concrete user session rather than a word-list
template. `python tools/dev/candidate-bench.py next` prints one authoring brief,
`submit` validates and appends a session (with `--dry-run` for validation only),
`status` reports quota progress, and `build` compiles the fixtures. `build --check`
verifies the committed files match the source byte for byte. Pinyin codes for full-spelling composition records are derived with
`pypinyin==0.55.0` plus reviewed polyphone overrides in
`tools/dev/candidate-bench.py`; review polyphonic and proper-name readings
when maintaining cases.

## Composition scenarios

`semantic-regression.json` and `semantic-calibration.json` partition cases by
`tag` (scenario): `no-context-character`, `context-character`,
`no-context-word`, `context-word`, `no-context-short`, `context-short`,
`no-context-long`, `context-long`, `variant-correction`, `session`,
`personalization` and `extension`. Each record also carries `domain` and a
`mechanisms` list used for slices.

Context sources:

- `session`: `before` replay steps commit earlier words and phrases.
- `host`: `context` is supplied before the caret with `context_kind: "host"`;
  the harness calls `set_left_context(LeftContext::Host(..))` so the whole
  prefix is authoritative. Records with `context_kind` omitted use portable
  `LeftContext::Provided(..)`. A record has at most one source.
- no context: neither `before` nor `context` is present.

Each `pair` has two records with the same code and scenario, different targets
and different context, used to measure counterfactual contextual ranking.
`variant-correction` groups a clean control and a spelling mutation (initials,
mixed, omission, transpose or neighbor) with the same target. Session cases
cover partial selection, backspace, punctuation, reset and continuous input.
Personalization cases carry isolated `learning_events` (including optional
`phrase_mode` and `previous_word` bigrams). `phrase-promotion` cases seed OOV
phrases (absent from the base dictionary) with
`phrase_mode: "promote_when_mature"`, canonical `token_path` readings and
`repeat` at or above the length-tiered threshold (2 for ≤4 chars, 3 for >4
chars). `bigram-context` cases replay `session` `before` steps; contrast
controls carry both `bigram-context` and `bigram-contrast`. Extension cases
cover emoji/symbol lookup, `uu` numeric conversion and `uu` date/time modes
with the fixed evaluation clock (2026-12-22 10:30:00 +08:00, Tuesday).

## Prediction scenarios

`prediction-regression.json` and `prediction-calibration.json` evaluate
`Engine::predict_next(left_context, top_k)` with `mode` `neural` (neural
next-character source only), `learned` (learned-word bigrams only) or `fusion`
(both sources). Each case supplies `left_context`, `expected`, `top_k` and, for
learned/fusion modes, non-empty `learning_events` whose bigram event ends in
`expected` with a matching `previous_word`. Results are slices by scenario
(`prediction-character`, `prediction-learned`, `prediction-fusion`), domain and
mechanism.

## Replay

`before` prepares the session. `type` inserts pinyin. `select` picks the
candidate by text and records the expected commit. Omit `expected` for a partial
selection, then use `commit` to check the complete composed text. `backspace`
and `reset` apply the corresponding session action. `literal` commits
punctuation through `Action::CommitText`; the engine clears committed context on
a literal fallback commit. Use dictionary-candidate commits for context seeds.
Session shorthand in the authoring source expands to these steps; keep
`before_text` chunks short natural words so each selection succeeds.

After replay, the harness types `code`, scores `expected` in the final snapshot
and checks the default commit. Keep each case within the engine's composition
limits (code ≤ 64 letters, preedit ≤ 256 UTF-16).
