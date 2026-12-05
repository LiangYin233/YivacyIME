import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import { hasTauri, invokeSettings } from "../ipc";
import type { CandidateTagConfig, CandidateUiConfig } from "../types";
import { DEFAULT_CANDIDATE_TAGS, DEFAULT_CANDIDATE_UI } from "./appearance";

const readAppearance = () => invokeSettings("candidate_get_ui_config", undefined);
const readTags = () => invokeSettings("candidate_get_tags", undefined);

/**
 * Subscribes the candidate window to appearance changes.
 *
 * Kept out of `appearance.ts` so the style helpers stay leaf imports: the
 * preview data imports `DEFAULT_CANDIDATE_UI`, and importing IPC here would
 * close a module cycle through the preview bridge.
 */
export function useCandidateAppearance(): CandidateUiConfig {
  return useCandidateSetting(DEFAULT_CANDIDATE_UI, "candidate-ui-changed", readAppearance, "候选框外观订阅失败");
}

export function useCandidateTags(): CandidateTagConfig {
  return useCandidateSetting(DEFAULT_CANDIDATE_TAGS, "candidate-tags-changed", readTags, "候选标签配置订阅失败");
}

function useCandidateSetting<T extends object>(
  initialValue: T, eventName: string, read: () => Promise<T | undefined>, errorMessage: string,
): T {
  const [value, setValue] = useState(initialValue);
  useEffect(() => {
    if (!hasTauri) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    let receivedChange = false;
    void listen<T>(eventName, (event) => {
      receivedChange = true;
      setValue(event.payload);
    }).then(async (dispose) => {
      if (disposed) { dispose(); return; }
      unlisten = dispose;
      const saved = await read();
      if (saved && !disposed && !receivedChange) setValue(saved);
    }).catch((error) => console.error(errorMessage, error));
    return () => { disposed = true; unlisten?.(); };
  }, [eventName, read, errorMessage]);
  return value;
}
