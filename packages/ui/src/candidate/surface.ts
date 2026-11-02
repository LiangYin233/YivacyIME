import { listen } from "@tauri-apps/api/event";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { finishCandidateExit, hasTauri, invokeSettings, sendCandidateTimingMark, syncCandidateContentSize } from "../ipc";
import type { CandidateSnapshot, CandidateUiConfig, CandidateWindowLimits } from "../types";
import { DEFAULT_CANDIDATE_UI } from "./appearance";
import { sameCandidateWindowGeometry, type CandidatePresentation, type CandidateWindowGeometry } from "./layout";

type SurfacePhase = "hidden" | "entering" | "shown" | "exiting";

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
      const config = await invokeSettings<CandidateUiConfig>("candidate_get_ui_config");
      if (config && !disposed && !receivedChange) setAppearance(config);
    }).catch((error) => console.error("候选框外观订阅失败", error));
    return () => { disposed = true; unlisten?.(); };
  }, []);
  return appearance;
}

/** Owns the measured presentation, native size acknowledgement and visibility transitions. */
export function useCandidateSurface(
  snapshot: CandidateSnapshot,
  presentation: CandidatePresentation | null,
  windowLimits: CandidateWindowLimits,
  appearance: CandidateUiConfig,
) {
  const [activePresentation, setActivePresentation] = useState<CandidatePresentation | null>(null);
  const [phase, setPhase] = useState<SurfacePhase>("hidden");
  const phaseRef = useRef<SurfacePhase>("hidden");
  const stageRef = useRef<HTMLDivElement>(null);
  const appearanceRef = useRef(appearance);
  appearanceRef.current = appearance;
  const exitTimer = useRef<number | null>(null);
  const hideGeneration = useRef<number | null>(null);
  const geometrySync = useRef<{
    version: number;
    pending: CandidateWindowGeometry | null;
    pendingPresentation: CandidatePresentation | null;
    applied: CandidateWindowGeometry | null;
  }>({ version: 0, pending: null, pendingPresentation: null, applied: null });

  const clearExitTimer = () => {
    if (exitTimer.current !== null) {
      window.clearTimeout(exitTimer.current);
      exitTimer.current = null;
    }
  };

  const updatePhase = (next: SurfacePhase) => {
    phaseRef.current = next;
    setPhase(next);
  };

  const invalidateGeometry = (keepApplied: boolean) => {
    const geometry = geometrySync.current;
    geometrySync.current = {
      version: geometry.version + 1,
      pending: null,
      pendingPresentation: null,
      applied: keepApplied ? geometry.applied : null,
    };
  };

  const cancelExit = () => {
    clearExitTimer();
    if (phaseRef.current === "exiting") updatePhase("shown");
  };

  const finishExit = () => {
    if (phaseRef.current !== "exiting") return;
    clearExitTimer();
    updatePhase("hidden");
    // Showing again requires a fresh acknowledgement even for identical dimensions.
    invalidateGeometry(false);
    setActivePresentation(null);
    if (hideGeneration.current !== null) finishCandidateExit(hideGeneration.current);
    hideGeneration.current = null;
  };

  const beginExit = () => {
    if (phaseRef.current !== "hidden") {
      clearExitTimer();
      updatePhase("exiting");
      exitTimer.current = window.setTimeout(finishExit, appearanceRef.current.exit_ms + 60);
    }
  };

  const updateVisibility = (next: CandidateSnapshot) => {
    const hasContent = next.visible
      && (next.candidates.length > 0 || (!next.selectable && phaseRef.current !== "hidden"));
    invalidateGeometry(hasContent);
    if (hasContent) cancelExit();
    else beginExit();
    return hasContent;
  };

  useEffect(() => clearExitTimer, []);

  useLayoutEffect(() => {
    if (!presentation) return;
    const frame = stageRef.current;
    if (!frame) return;
    const sync = () => {
      const bounds = frame.getBoundingClientRect();
      const geometry: CandidateWindowGeometry = {
        width: Math.ceil(bounds.width), height: Math.ceil(bounds.height),
        anchor: snapshot.anchor, limits: windowLimits,
      };
      const current = geometrySync.current;
      if (current.pending === null && sameCandidateWindowGeometry(current.applied, geometry)) {
        setActivePresentation(presentation);
        return;
      }
      if (current.pending !== null && sameCandidateWindowGeometry(current.pending, geometry)) {
        // Tail batches can extend pagination while its current page is being sized.
        geometrySync.current = { ...current, pendingPresentation: presentation };
        return;
      }
      const version = current.version + 1;
      geometrySync.current = { ...current, version, pending: geometry, pendingPresentation: presentation };
      const result = hasTauri
        ? syncCandidateContentSize(geometry.width, geometry.height, snapshot)
        : Promise.resolve(true);
      void result.then((applied) => {
        const latest = geometrySync.current;
        if (latest.version !== version) return;
        const nextPresentation = latest.pendingPresentation ?? presentation;
        geometrySync.current = {
          version, pending: null, pendingPresentation: null,
          applied: applied ? geometry : latest.applied,
        };
        if (applied) {
          setActivePresentation(nextPresentation);
          if (phaseRef.current === "hidden") {
            cancelExit();
            hideGeneration.current = null;
            updatePhase("entering");
            const revision = nextPresentation.snapshot.native_revision;
            window.requestAnimationFrame(() =>
              window.requestAnimationFrame(() => sendCandidateTimingMark("first_frame", revision)));
          }
        }
      });
    };
    const observer = new ResizeObserver(sync);
    observer.observe(frame);
    sync();
    return () => observer.disconnect();
  }, [snapshot, presentation, windowLimits]);

  return {
    activePresentation, stageRef,
    surfaceShown: phase !== "hidden",
    entering: phase === "entering",
    exiting: phase === "exiting",
    invalidateGeometry, updateVisibility, finishExit,
    isShown: () => phaseRef.current !== "hidden",
    requestHide: (generation: number) => { hideGeneration.current = generation; },
    clearHideRequest: () => { hideGeneration.current = null; },
    finishEnter: () => {
      if (phaseRef.current === "entering") updatePhase("shown");
      sendCandidateTimingMark("enter_end", activePresentation?.snapshot.native_revision);
    },
  };
}
