import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { CANDIDATE_THEMES } from "./themes.ts";

/*
 * TypeScript cannot see SCSS, so this guards the seam between the palette list
 * and the stylesheet that actually paints it: a palette added to
 * `CANDIDATE_THEMES` without a matching block would silently fall back to the
 * green defaults in the candidate window.
 */
const source = readFileSync(new URL("./styles/_candidate.scss", import.meta.url), "utf8");

const CANDIDATE_TOKENS = [
  "--candidate-bg",
  "--candidate-fg",
  "--candidate-border",
  "--candidate-accent",
  "--candidate-selection",
  "--candidate-muted",
];
const CARD_TOKENS = ["--theme-band-1", "--theme-band-2", "--theme-band-3", "--theme-ink"];

function themeBlocks() {
  const blocks = new Map();
  const pattern = /\[data-candidate-theme="([a-z]+)"\]\s*\{([^}]*)\}/g;
  for (const [, id, body] of source.matchAll(pattern)) {
    const declarations = new Map();
    for (const [, name, value] of body.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/g)) {
      declarations.set(name, value.trim());
    }
    blocks.set(id, declarations);
  }
  return blocks;
}

test("every declared palette has a complete colour block", () => {
  const blocks = themeBlocks();
  for (const theme of CANDIDATE_THEMES) {
    const declarations = blocks.get(theme.id);
    assert.ok(declarations, `missing [data-candidate-theme="${theme.id}"] block`);
    for (const token of [...CANDIDATE_TOKENS, ...CARD_TOKENS]) {
      assert.ok(declarations.has(token), `${theme.id} is missing ${token}`);
    }
  }
});

test("the stylesheet declares no palette the settings page cannot pick", () => {
  const declared = [...themeBlocks().keys()].sort();
  assert.deepEqual(declared, CANDIDATE_THEMES.map((theme) => theme.id).sort());
});

test("candidate palettes contain no kind-badge colours", () => {
  assert.doesNotMatch(source, /--candidate-(?:badge|badge-text|selected-badge|disabled-badge)\s*:/);
});

test("palette names are unique and non-empty", () => {
  const names = CANDIDATE_THEMES.map((theme) => theme.name);
  assert.ok(names.every((name) => name.trim().length > 0));
  assert.equal(new Set(names).size, names.length);

  // The stylesheet uppercases `en`, so uniqueness has to be checked on the
  // rendered form; mixed case would let two cards read the same.
  const english = CANDIDATE_THEMES.map((theme) => theme.en.toUpperCase());
  assert.ok(english.every((name) => /^[A-Z ]+$/.test(name)), "en must be latin letters and spaces");
  assert.equal(new Set(english).size, english.length);
});
