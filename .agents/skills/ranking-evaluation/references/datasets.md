# Semantic Bench datasets

| Fixture | Cases | Purpose |
| --- | ---: | --- |
| `tests/fixtures/semantic-regression.json` | 1,000 | Fixed regression |
| `tests/fixtures/semantic-calibration.json` | 250 | Independent tuning |
| `tests/fixtures/semantic-topical-2026-12-05.json` | 24 | Dated topical coverage |
| `tests/fixtures/golden.json` | 12 actions | Engine action and snapshot contract |

The fixed regression set contains 350 conversion cases, 100 same-code pairs
and 50 neutral controls, 100 typo or shorthand cases with 100 clean controls,
150 sessions and 50 long-tail cases. Neutral cases reuse a contrast target
and input code with an empty initial session. Sessions cover partial
selection, backspace, punctuation, reset and continued input.

Project-authored prompts and controlled spelling mutations supply most cases.
The conversion strata also include 260 Tatoeba sentences in regression and 21
in calibration. Tatoeba contributions use [CC BY 2.0 FR](https://creativecommons.org/licenses/by/2.0/fr/).
Each case credits its contributor and links to the original sentence. The
frozen TSV retains the source text and contributor for reproducibility.
The fixture removes terminal Chinese sentence punctuation and adds pinyin
annotations. The selected sentences came from the
[Mandarin detailed export](https://downloads.tatoeba.org/exports/per_language/cmn/cmn_sentences_detailed.tsv.bz2),
retrieved on 2026-12-05, SHA-256
`a947161d29540c1fc4e0aa06f8444fbdbf28b4899a09217159fadec3a9c2f264`.
Training overlap with imported public sentences is unknown.

Use `pypinyin==0.55.0` to regenerate with
`python tools/dev/prepare-semantic-bench.py`. Use `--check` to verify that
the committed files match the generator byte for byte. Review polyphonic and
proper-name readings when maintaining cases. Keep near-duplicates, spelling
variants and same-code contrasts together. Each pair has two cases with the
same code and different targets. A topical refresh creates a dated fixture
with source URLs and independently authored prompts. Score each dated
fixture separately.

## Replay

`before` prepares the session. `type` inserts pinyin. `select` picks the
candidate by text and records the expected commit. Omit `expected` for
a partial selection, then use `commit` to check the complete composed text.
`backspace` and `reset` apply the corresponding session action. `literal`
commits punctuation through `Action::CommitText`. The engine clears committed
context on a literal fallback commit. Use dictionary-candidate commits for
context seeds.

After the replay, the harness types `code`, scores `expected` in the final
snapshot and checks the default commit. Keep each example within the engine's
composition limits. For imported data, retain source revision, license and
readings, and check for overlap with model training corpora.
