# Parsing rules

Reference for the importer's inference and validation. Read this when a row parses differently than expected. Workflow, commands, and the check-versus-import distinction are in [SKILL.md](../SKILL.md).

## Delimiter inference comes first

Whitespace-delimited rows are resolved positionally, which is the most common source of "the importer split my row wrong":

- When `text` precedes `code`, the first token is the text and the remaining tokens are joined with spaces to form the code.
- When `code` precedes `text`, the first token is the code and the remaining tokens are joined with spaces to form the text.
- Spaces inside a code preserve syllable boundaries.

Weight parsing is part of the same inference, not a separate step. An absent or empty weight means zero. For tab-delimited rows a non-empty weight must be finite and between zero and `i32::MAX`, and decimal values are rounded. For whitespace-delimited rows a malformed weight may be absorbed into the inferred text or code field instead of raising a weight error.

Use tabs when weights are present and need reliable validation, or when the source does not fit either layout.

## Columns

Tab-delimited rows follow the declared `columns` order, which may list `text`, `code`, and optionally `weight` in any order. An explicit `columns` value must be a sequence of unique strings naming supported fields; an invalid definition is an error raised before any row is imported.

## Code normalization and readings

- Fields are trimmed, code characters are lowercased, and NFC normalization is **not** applied.
- Spaces and apostrophes delimit source syllables.
- When every delimited component is a valid canonical full-Pinyin syllable, the sequence is retained as the authoritative reading.
- An unseparated valid single syllable is authoritative as one syllable.
- Any other unseparated or custom code receives one deterministic compatibility reading. That split is not an exhaustive set of possible pronunciations, so do not infer pronunciation coverage from it.

## Literal codes

A YAML header may set `yivacy_code_kind: literal` for a file of custom shortcuts. Those codes are kept for literal lookup and excluded from pinyin-reading search even when a shortcut happens to spell a valid syllable, such as `wa`. Codes outside the alphabet or the length limit are errors.

## Duplicates

Duplicate `(code, syllable sequence, text)` rows are merged by maximum weight and produce a warning. Different authoritative readings stay separate even when their flattened codes and resulting text are identical.

## Hard limits

| Constraint | Value |
| --- | --- |
| Text | Non-empty, at most 256 characters |
| Code | Non-empty, at most 64 Unicode scalar values, characters from `a-z` only |
| Syllable | At most 6 characters |

`ü` is not allowed in a code. Write it as `v`; canonicalization maps the `v` spelling back for `l`/`n` and for `j`/`q`/`x` according to the rule table.

A shortcut code that spells a valid syllable is still a code, not a reading; see the literal section above.
