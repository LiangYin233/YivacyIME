import { useEffect, useState, useSyncExternalStore } from "react";
import { hasTauri, invokeSettings, listenCandidateTagsChanged, listenCandidateUiChanged } from "../ipc";
import type { CandidateTagConfig, CandidateUiConfig } from "../types";
import { DEFAULT_CANDIDATE_TAGS, DEFAULT_CANDIDATE_UI, type CandidateColorMode } from "./appearance";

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

const readAppearance = () => invokeSettings("candidate_get_ui_config", undefined);
const readTags = () => invokeSettings("candidate_get_tags", undefined);

/**
 * Subscribes the candidate window to appearance changes.
 *
 * Kept out of `appearance.ts` so the style helpers stay leaf imports: the
 * preview data imports `DEFAULT_CANDIDATE_UI`, and importing IPC here would
 * close a module cycle through the preview bridge.
 */
export function useCandidateAppearance(): CandidateUiConfig | null {
  return useCandidateSetting(DEFAULT_CANDIDATE_UI, listenCandidateUiChanged, readAppearance, "候选框外观订阅失败", hasTauri);
}

export function useCandidateTags(): CandidateTagConfig {
  return useCandidateSetting(DEFAULT_CANDIDATE_TAGS, listenCandidateTagsChanged, readTags, "候选标签配置订阅失败") ?? DEFAULT_CANDIDATE_TAGS;
}

function useCandidateSetting<T extends object>(
  initialValue: T, listen: (handler: (payload: T) => void) => Promise<() => void>,
  read: () => Promise<T | undefined>, errorMessage: string,
  waitForInitialRead = false,
): T | null {
  const [value, setValue] = useState<T | null>(waitForInitialRead ? null : initialValue);
  useEffect(() => {
    if (!hasTauri) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    let receivedChange = false;
    void listen((payload) => {
      receivedChange = true;
      setValue(payload);
    }).then(async (dispose) => {
      if (disposed) { dispose(); return; }
      unlisten = dispose;
      const saved = await read();
      if (!disposed && !receivedChange) setValue(saved ?? initialValue);
    }).catch((error) => {
      console.error(errorMessage, error);
      if (!disposed && !receivedChange) setValue(initialValue);
    });
    return () => { disposed = true; unlisten?.(); };
  }, [listen, read, errorMessage, initialValue]);
  return value;
}
