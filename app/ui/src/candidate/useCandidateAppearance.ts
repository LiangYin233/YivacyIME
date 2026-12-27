import { useEffect, useState, useSyncExternalStore } from "react";
import { getCandidatePreferences, hasTauri, subscribeEvent } from "../ipc";
import type { CandidatePreferences } from "../types";
import { DEFAULT_CANDIDATE_TAGS, DEFAULT_CANDIDATE_UI, type CandidateColorMode } from "./appearance";

const DEFAULT_CANDIDATE_PREFERENCES: CandidatePreferences = {
  candidate_ui: DEFAULT_CANDIDATE_UI,
  candidate_tags: DEFAULT_CANDIDATE_TAGS,
};

const colorScheme = "(prefers-color-scheme: dark)";

function subscribeColorMode(onChange: () => void) {
  const media = window.matchMedia(colorScheme);
  media.addEventListener("change", onChange);
  return () => media.removeEventListener("change", onChange);
}

function systemColorMode(): CandidateColorMode {
  return window.matchMedia(colorScheme).matches ? "dark" : "light";
}

export function useSystemColorMode(): CandidateColorMode {
  return useSyncExternalStore(subscribeColorMode, systemColorMode);
}

/**
 * Subscribes the candidate window to appearance and tag-annotation changes.
 *
 * Kept out of `appearance.ts` so the style helpers stay leaf imports: the
 * preview data imports `DEFAULT_CANDIDATE_UI`, and importing IPC here would
 * close a module cycle through the preview bridge.
 */
export function useCandidatePreferences(): CandidatePreferences | null {
  const [value, setValue] = useState<CandidatePreferences | null>(
    hasTauri ? null : DEFAULT_CANDIDATE_PREFERENCES,
  );
  useEffect(() => {
    if (!hasTauri) return;
    let disposed = false;
    let receivedChange = false;
    const fail = (error: unknown) => {
      console.error("候选框偏好订阅失败", error);
      if (!disposed && !receivedChange) setValue(DEFAULT_CANDIDATE_PREFERENCES);
    };
    const unsubscribe = subscribeEvent(
      "candidate-preferences-changed",
      (payload) => {
        receivedChange = true;
        setValue(payload);
      },
      {
        onReady: () => {
          void getCandidatePreferences().then((saved) => {
            if (!disposed && !receivedChange) setValue(saved ?? DEFAULT_CANDIDATE_PREFERENCES);
          }).catch(fail);
        },
        onError: fail,
      },
    );
    return () => { disposed = true; unsubscribe(); };
  }, []);
  return value;
}
