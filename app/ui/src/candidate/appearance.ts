import type { CSSProperties } from "react";
import {
  DEFAULT_CANDIDATES_PER_PAGE,
  DEFAULT_CANDIDATE_ENTER_MS,
  DEFAULT_CANDIDATE_EXIT_MS,
  DEFAULT_CANDIDATE_HIGHLIGHT_MS,
} from "../runtimeContracts";
import type {
  CandidateColors,
  CandidateItem,
  CandidateTag,
  CandidateTagConfig,
  CandidateUiConfig,
} from "../types";
import candidateThemesJson from "../../candidate-themes.json";

export const CANDIDATE_THEMES = candidateThemesJson;

export const DEFAULT_CANDIDATE_UI: CandidateUiConfig = {
  layout: "horizontal",
  candidates_per_page: DEFAULT_CANDIDATES_PER_PAGE,
  colors: CANDIDATE_THEMES.find((theme) => theme.id === "green")!.colors,
  dark_colors: CANDIDATE_THEMES.find((theme) => theme.id === "dark")!.colors,
  enter_ms: DEFAULT_CANDIDATE_ENTER_MS,
  exit_ms: DEFAULT_CANDIDATE_EXIT_MS,
  highlight_ms: DEFAULT_CANDIDATE_HIGHLIGHT_MS,
  candidate_menu_enabled: true,
};

export const DEFAULT_CANDIDATE_TAGS: CandidateTagConfig = {
  gram: false,
  user: true,
  onnx: false,
  correction: true,
};

const TAG_LABELS: Record<CandidateTag, string> = {
  correction: "纠错",
  gram: "gram",
  onnx: "onnx",
  user: "user",
};

export function candidateTagKey(tags: CandidateTagConfig): string {
  return `${Number(tags.gram)}${Number(tags.user)}${Number(tags.onnx)}${Number(tags.correction)}`;
}

export function formatCandidateAnnotation(
  item: CandidateItem,
  tags: CandidateTagConfig,
): string | null {
  const parts: string[] = [];
  if (item.tags) {
    for (const tag of item.tags) {
      if (tags[tag]) parts.push(TAG_LABELS[tag]);
    }
  }
  if (item.annotation) parts.push(item.annotation);
  return parts.length ? parts.join(" · ") : null;
}

export const CANDIDATE_COLOR_KEYS: readonly (keyof CandidateColors)[] = [
  "background",
  "foreground",
  "border",
  "accent",
  "selection",
  "muted",
];

export type CandidateColorMode = "light" | "dark";

export function candidateAppearanceStyle(config: CandidateUiConfig, mode: CandidateColorMode): CSSProperties {
  const colors = mode === "dark" ? config.dark_colors : config.colors;
  return {
    "--candidate-bg": colors.background,
    "--candidate-fg": colors.foreground,
    "--candidate-border": colors.border,
    "--candidate-accent": colors.accent,
    "--candidate-selection": colors.selection,
    "--candidate-muted": colors.muted,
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
    CANDIDATE_COLOR_KEYS.every((key) => theme.colors[key].toUpperCase() === colors[key].toUpperCase()),
  );
}
