import type { CSSProperties } from "react";
import type { CandidateColors, CandidateUiConfig } from "../types";
import { CANDIDATE_THEMES } from "../themes";

export const DEFAULT_CANDIDATE_UI: CandidateUiConfig = {
  candidates_per_page: 7,
  colors: CANDIDATE_THEMES.find((theme) => theme.id === "green")!.colors,
  enter_ms: 100,
  exit_ms: 100,
  highlight_ms: 140,
};

const COLOR_FIELDS = ["background", "foreground", "border", "accent", "selection", "muted"] as const;

function colorStyle(colors: CandidateColors) {
  return {
    "--candidate-bg": colors.background,
    "--candidate-fg": colors.foreground,
    "--candidate-border": colors.border,
    "--candidate-accent": colors.accent,
    "--candidate-selection": colors.selection,
    "--candidate-muted": colors.muted,
  };
}

export function candidateAppearanceStyle(config: CandidateUiConfig): CSSProperties {
  return {
    ...colorStyle(config.colors),
    "--candidate-enter": `${config.enter_ms}ms`,
    "--candidate-exit": `${config.exit_ms}ms`,
    "--candidate-highlight": `${config.highlight_ms}ms`,
  } as CSSProperties;
}

export function candidateThemeStyle(theme: (typeof CANDIDATE_THEMES)[number]): CSSProperties {
  return {
    "--theme-band-1": theme.swatches[0],
    "--theme-band-2": theme.swatches[1],
    "--theme-band-3": theme.swatches[2],
    "--theme-ink": theme.ink,
  } as CSSProperties;
}

export function candidateThemeForColors(colors: CandidateColors) {
  return CANDIDATE_THEMES.find((theme) =>
    COLOR_FIELDS.every((key) => theme.colors[key].toUpperCase() === colors[key].toUpperCase()),
  );
}
