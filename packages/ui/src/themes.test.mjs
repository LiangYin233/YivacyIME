import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { installUiDom, loadUiModule } from "./test-support.mjs";

const themesJson = JSON.parse(
  readFileSync(new URL("../candidate-themes.json", import.meta.url), "utf8"),
);

test("generated themes.ts matches candidate-themes.json with valid palettes", async () => {
  const dom = installUiDom({ tauri: false });
  try {
    const { CANDIDATE_THEMES } = await loadUiModule("src/themes.ts");
    const {
      DEFAULT_CANDIDATE_UI,
      candidateAppearanceStyle,
      candidateThemeForColors,
    } = await loadUiModule("src/candidate/appearance.ts");

    assert.equal(CANDIDATE_THEMES.length, themesJson.length);
    assert.deepEqual(CANDIDATE_THEMES, themesJson);

    const ids = new Set();
    const hexColor = /^#[0-9A-Fa-f]{6}([0-9A-Fa-f]{2})?$/;
    const colorKeys = ["background", "foreground", "border", "accent", "selection", "muted"];

    for (const theme of CANDIDATE_THEMES) {
      assert.ok(!ids.has(theme.id), `duplicate theme id: ${theme.id}`);
      ids.add(theme.id);
      for (const key of colorKeys) {
        assert.match(theme.colors[key], hexColor, `${theme.id}.colors.${key}`);
      }
      assert.equal(theme.swatches.length, 3);
      assert.match(theme.ink, hexColor);

      // Theme lookup must be case-insensitive across hex letters.
      const lowerColors = Object.fromEntries(
        colorKeys.map((key) => [key, theme.colors[key].toLowerCase()]),
      );
      assert.equal(candidateThemeForColors(lowerColors)?.id, theme.id);
    }

    assert.equal(candidateThemeForColors(DEFAULT_CANDIDATE_UI.colors)?.id, "green");
    assert.equal(candidateThemeForColors(DEFAULT_CANDIDATE_UI.dark_colors)?.id, "dark");
    assert.equal(
      candidateThemeForColors({ ...DEFAULT_CANDIDATE_UI.colors, accent: "#123456" }),
      undefined,
    );

    const style = candidateAppearanceStyle(DEFAULT_CANDIDATE_UI, "light");
    assert.equal(style["--candidate-accent"], DEFAULT_CANDIDATE_UI.colors.accent);
    assert.equal(candidateAppearanceStyle(DEFAULT_CANDIDATE_UI, "dark")["--candidate-accent"], DEFAULT_CANDIDATE_UI.dark_colors.accent);
    assert.equal(style["--candidate-enter"], `${DEFAULT_CANDIDATE_UI.enter_ms}ms`);
  } finally {
    await dom.cleanup();
  }
});
