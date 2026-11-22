import { listen } from "@tauri-apps/api/event";
import { useEffect, useState, type CSSProperties } from "react";
import { hasTauri, invokeSettings } from "../ipc";
import {
  DEFAULT_CANDIDATES_PER_PAGE,
  DEFAULT_CANDIDATE_ENTER_MS,
  DEFAULT_CANDIDATE_EXIT_MS,
  DEFAULT_CANDIDATE_HIGHLIGHT_MS,
} from "../runtimeContracts";
import type { CandidateColors, CandidateUiConfig } from "../types";
import { CANDIDATE_THEMES } from "../themes";

export const DEFAULT_CANDIDATE_UI: CandidateUiConfig = {
  candidates_per_page: DEFAULT_CANDIDATES_PER_PAGE,
  colors: CANDIDATE_THEMES.find((theme) => theme.id === "green")!.colors,
  enter_ms: DEFAULT_CANDIDATE_ENTER_MS,
  exit_ms: DEFAULT_CANDIDATE_EXIT_MS,
  highlight_ms: DEFAULT_CANDIDATE_HIGHLIGHT_MS,
};

export const CANDIDATE_COLOR_KEYS: readonly (keyof CandidateColors)[] = [
  "background",
  "foreground",
  "border",
  "accent",
  "selection",
  "muted",
];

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
    CANDIDATE_COLOR_KEYS.every((key) => theme.colors[key].toUpperCase() === colors[key].toUpperCase()),
  );
}

export function useCandidateAppearance() {
  const [appearance, setAppearance] = useState<CandidateUiConfig>(DEFAULT_CANDIDATE_UI);
  useEffect(() => {
    if (!hasTauri) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    let receivedChange = false;
    void listen<CandidateUiConfig>("candidate-ui-changed", (event) => {
      receivedChange = true;
      setAppearance(event.payload);
    }).then(async (dispose) => {
      if (disposed) { dispose(); return; }
      unlisten = dispose;
      const config = await invokeSettings("candidate_get_ui_config", undefined);
      if (config && !disposed && !receivedChange) setAppearance(config);
    }).catch((error) => console.error("候选框外观订阅失败", error));
    return () => { disposed = true; unlisten?.(); };
  }, []);
  return appearance;
}
