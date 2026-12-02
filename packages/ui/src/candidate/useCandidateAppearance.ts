import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import { hasTauri, invokeSettings } from "../ipc";
import type { CandidateTagConfig, CandidateUiConfig } from "../types";
import { DEFAULT_CANDIDATE_TAGS, DEFAULT_CANDIDATE_UI } from "./appearance";

/**
 * Subscribes the candidate window to appearance changes.
 *
 * Kept out of `appearance.ts` so the style helpers stay leaf imports: the
 * preview data imports `DEFAULT_CANDIDATE_UI`, and importing IPC here would
 * close a module cycle through the preview bridge.
 */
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

export function useCandidateTags(): CandidateTagConfig {
  const [tags, setTags] = useState<CandidateTagConfig>(DEFAULT_CANDIDATE_TAGS);
  useEffect(() => {
    if (!hasTauri) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    let receivedChange = false;
    void listen<CandidateTagConfig>("candidate-tags-changed", (event) => {
      receivedChange = true;
      setTags(event.payload);
    }).then(async (dispose) => {
      if (disposed) { dispose(); return; }
      unlisten = dispose;
      const saved = await invokeSettings("candidate_get_tags", undefined);
      if (saved && !disposed && !receivedChange) setTags(saved);
    }).catch((error) => console.error("候选标签配置订阅失败", error));
    return () => { disposed = true; unlisten?.(); };
  }, []);
  return tags;
}
