import type { CSSProperties } from "react";
import type { CandidateUiConfig } from "../types";

export const DEFAULT_CANDIDATE_UI: CandidateUiConfig = {
  candidates_per_page: 7, theme: "green", enter_ms: 100, exit_ms: 100, highlight_ms: 140,
};

export function candidateAppearanceStyle(config: CandidateUiConfig): CSSProperties {
  return {
    "--candidate-enter": `${config.enter_ms}ms`,
    "--candidate-exit": `${config.exit_ms}ms`,
    "--candidate-highlight": `${config.highlight_ms}ms`,
  } as CSSProperties;
}
