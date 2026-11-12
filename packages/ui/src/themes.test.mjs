import assert from "node:assert/strict";
import { test } from "node:test";
import { CANDIDATE_THEMES } from "./themes.ts";

const HEX_COLOR = /^#[0-9a-f]{6}(?:[0-9a-f]{2})?$/i;
const CANDIDATE_COLORS = ["background", "foreground", "border", "accent", "selection", "muted"];

test("every preset declares valid candidate and card colors", () => {
  for (const theme of CANDIDATE_THEMES) {
    for (const color of CANDIDATE_COLORS) assert.match(theme.colors[color], HEX_COLOR, `${theme.id}.${color}`);
    assert.equal(theme.swatches.length, 3, `${theme.id} needs three card swatches`);
    for (const color of [...theme.swatches, theme.ink]) assert.match(color, HEX_COLOR, `${theme.id} card color`);
  }
});

test("preset ids and names are unique", () => {
  const ids = CANDIDATE_THEMES.map((theme) => theme.id);
  assert.equal(new Set(ids).size, ids.length);
  const names = CANDIDATE_THEMES.map((theme) => theme.name);
  assert.ok(names.every((name) => name.trim().length > 0));
  assert.equal(new Set(names).size, names.length);
});

test("English preset names are unique and displayable", () => {
  const english = CANDIDATE_THEMES.map((theme) => theme.en.toUpperCase());
  assert.ok(english.every((name) => /^[A-Z ]+$/.test(name)), "en must be latin letters and spaces");
  assert.equal(new Set(english).size, english.length);
});
