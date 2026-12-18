import assert from "node:assert/strict";
import test from "node:test";
import { loadUiModules } from "./test-support.mjs";

test("candidate theme lookup and appearance styles follow the configured palettes", async () => {
  const {
    themes: { CANDIDATE_THEMES },
    appearance: { DEFAULT_CANDIDATE_UI, candidateAppearanceStyle, candidateThemeForColors },
  } = await loadUiModules({
    themes: "src/themes.ts",
    appearance: "src/candidate/appearance.ts",
  });

  assert.equal(candidateThemeForColors(DEFAULT_CANDIDATE_UI.colors)?.id, "green");
  assert.equal(candidateThemeForColors(DEFAULT_CANDIDATE_UI.dark_colors)?.id, "dark");
  const ids = new Set();
  const hexColor = /^#[0-9A-Fa-f]{6}([0-9A-Fa-f]{2})?$/;
  const colorKeys = ["background", "foreground", "border", "accent", "selection", "muted"];
  for (const theme of CANDIDATE_THEMES) {
    assert.ok(!ids.has(theme.id), `duplicate theme id: ${theme.id}`);
    ids.add(theme.id);
    for (const key of colorKeys) {
      assert.match(theme.colors[key], hexColor, `${theme.id}.colors.${key}`);
    }
    assert.match(theme.ink, hexColor);
    assert.equal(theme.swatches.length, 3);
    const lowerColors = Object.fromEntries(
      Object.entries(theme.colors).map(([key, value]) => [key, value.toLowerCase()]),
    );
    assert.equal(candidateThemeForColors(lowerColors)?.id, theme.id);
  }
  assert.equal(
    candidateThemeForColors({ ...DEFAULT_CANDIDATE_UI.colors, accent: "#123456" }),
    undefined,
  );

  const light = candidateAppearanceStyle(DEFAULT_CANDIDATE_UI, "light");
  assert.equal(light["--candidate-accent"], DEFAULT_CANDIDATE_UI.colors.accent);
  assert.equal(light["--candidate-enter"], `${DEFAULT_CANDIDATE_UI.enter_ms}ms`);
  assert.equal(
    candidateAppearanceStyle(DEFAULT_CANDIDATE_UI, "dark")["--candidate-bg"],
    DEFAULT_CANDIDATE_UI.dark_colors.background,
  );
});
