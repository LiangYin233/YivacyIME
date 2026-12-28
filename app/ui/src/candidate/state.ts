import { hasTauri } from "../ipc";
import { CANDIDATE_WINDOW_MAX_HEIGHT_PX } from "../runtimeContracts";
import type {
  CandidateAppendEvent,
  CandidateIntent,
  CandidateItem,
  CandidateSnapshot,
  CandidateStateUpdate,
  CandidateWindowLimits,
} from "../types";
import {
  applyCandidateIntent,
  candidateNavigationForLayout,
  sameCandidateAnchor,
  updateCandidateWindowLimits,
  type CandidateNavigationState,
  type CandidatePageLayout,
  type CandidatePresentation,
} from "./layout";

// `visible` permits presentation. The native window opens only after this
// surface has measured a nonempty page and synchronized its content size.
const INITIAL_SNAPSHOT: CandidateSnapshot = {
  generation: 0,
  selected_id: null,
  visible: false,
  selectable: false,
  anchor: { left: 0, top: 0, right: 0, bottom: 0 },
  candidates: [],
};
const DEFAULT_WINDOW_LIMITS: CandidateWindowLimits = {
  maxWindowWidth: Math.max(
    window.screen.availWidth,
    window.innerWidth,
  ) || Number.POSITIVE_INFINITY,
  maxWindowHeight: CANDIDATE_WINDOW_MAX_HEIGHT_PX,
};
// A compact fallback keeps the initial page usable when native display
// metrics are unavailable. Native geometry still clamps to the
// actual work area.
const FALLBACK_WINDOW_LIMITS: CandidateWindowLimits = {
  maxWindowWidth: 320,
  maxWindowHeight: CANDIDATE_WINDOW_MAX_HEIGHT_PX,
};

type SurfacePhase = "hidden" | "entering" | "shown" | "exiting";

type CandidateAppState = {
  snapshot: CandidateSnapshot;
  windowLimits: CandidateWindowLimits;
  pageLayout: CandidatePageLayout | null;
  appendedFrom: CandidateItem[] | null;
  preserveNavigation: boolean;
  navigation: CandidateNavigationState;
  pendingIntents: CandidateIntent[];
  animatedHighlightNavigationId: number | null;
  cacheRevision: number;
  phase: SurfacePhase;
  hideGeneration: number | null;
  exitedGeneration: number | null;
  activePresentation: CandidatePresentation | null;
};

export type CandidateAction =
  | { type: "snapshot"; snapshot: CandidateSnapshot }
  | {
      type: "state";
      stateUpdate: CandidateStateUpdate;
      nativeRevision: number;
      limits?: CandidateWindowLimits | null;
      hideGeneration?: number | null;
    }
  | { type: "append"; batch: CandidateAppendEvent }
  | { type: "display_changed"; limits: CandidateWindowLimits | null }
  | { type: "layout_computed"; layout: CandidatePageLayout; preserve: boolean }
  | { type: "intent"; intent: CandidateIntent }
  | { type: "page_change"; delta: -1 | 1 }
  | { type: "surface_applied"; presentation: CandidatePresentation }
  | { type: "finish_enter" }
  | { type: "finish_exit" };

export function initialCandidateState(): CandidateAppState {
  return {
    snapshot: INITIAL_SNAPSHOT,
    windowLimits: hasTauri ? FALLBACK_WINDOW_LIMITS : DEFAULT_WINDOW_LIMITS,
    pageLayout: null,
    appendedFrom: null,
    preserveNavigation: false,
    navigation: { pageIndex: 0, selectedId: null, navigationId: 0 },
    pendingIntents: [],
    animatedHighlightNavigationId: null,
    cacheRevision: 0,
    phase: "hidden",
    hideGeneration: null,
    exitedGeneration: null,
    activePresentation: null,
  };
}

function hasVisibleContent(snapshot: CandidateSnapshot): boolean {
  return snapshot.visible && snapshot.candidates.length > 0;
}

function applyStateUpdate(
  snapshot: CandidateSnapshot,
  stateUpdate: CandidateStateUpdate,
  nativeRevision: number,
): CandidateSnapshot {
  return {
    ...snapshot,
    visible: stateUpdate.visible,
    selectable: stateUpdate.selectable,
    anchor: stateUpdate.anchor,
    native_revision: nativeRevision,
  };
}

function transitionVisibility(
  state: CandidateAppState,
  snapshot: CandidateSnapshot,
  immediate = false,
): Pick<CandidateAppState, "phase" | "hideGeneration" | "exitedGeneration" | "activePresentation"> & { hasContent: boolean } {
  const hasContent = hasVisibleContent(snapshot);
  const phase: SurfacePhase = hasContent
    ? (state.phase === "exiting" ? "shown" : state.phase)
    : (immediate || state.phase === "hidden" ? "hidden" : "exiting");
  return {
    phase,
    hasContent,
    hideGeneration: hasContent || (immediate && phase === "hidden") ? null : state.hideGeneration,
    exitedGeneration: phase === "hidden" ? state.exitedGeneration : null,
    activePresentation: phase === "hidden" ? null : state.activePresentation,
  };
}

function applyIntents(
  current: CandidateNavigationState,
  starts: number[],
  candidates: CandidateItem[],
  intents: CandidateIntent[],
): { navigation: CandidateNavigationState; animatedHighlightNavigationId: number | null } {
  let next = current;
  let crossedPage = false;
  let movedOnPage = false;
  for (const intent of intents) {
    const before = next;
    next = applyCandidateIntent(next, starts, candidates, intent);
    if (next !== before) {
      if (next.pageIndex !== before.pageIndex) crossedPage = true;
      movedOnPage ||= "move" in intent.nav
        && next.pageIndex === before.pageIndex
        && next.selectedId !== before.selectedId;
    }
  }
  return {
    navigation: next,
    animatedHighlightNavigationId: !crossedPage && movedOnPage ? next.navigationId : null,
  };
}

export function candidateReducer(state: CandidateAppState, action: CandidateAction): CandidateAppState {
  switch (action.type) {
    case "snapshot": {
      const incoming = action.snapshot;
      if (
        incoming.native_revision !== undefined
        && state.snapshot.native_revision !== undefined
        && incoming.native_revision <= state.snapshot.native_revision
      ) {
        return state;
      }
      const next = action.snapshot;
      const { hasContent, ...vis } = transitionVisibility(state, next, false);
      const preserveNavigation = hasContent && next.candidates.length > 0 && !next.selectable && state.phase !== "hidden";
      return {
        ...state,
        ...vis,
        hideGeneration: hasContent ? null : (next.hide_generation ?? vis.hideGeneration),
        windowLimits: updateCandidateWindowLimits(state.windowLimits, next.limits ?? null),
        snapshot: next,
        appendedFrom: null,
        preserveNavigation,
        pageLayout: next.candidates.length === 0 ? null : state.pageLayout,
        navigation: next.candidates.length === 0
          ? { pageIndex: 0, selectedId: null, navigationId: 0 }
          : { ...state.navigation, navigationId: 0 },
        pendingIntents: [],
        animatedHighlightNavigationId: null,
      };
    }

    case "state": {
      const { stateUpdate, nativeRevision, limits, hideGeneration } = action;
      const current = state.snapshot;
      if (current.native_revision === undefined && current.candidates.length === 0) {
        return state;
      }
      if (current.native_revision !== undefined && nativeRevision < current.native_revision) return state;
      if (
        current.native_revision !== undefined
        && nativeRevision === current.native_revision
        && (hideGeneration === undefined || hideGeneration === null)
      ) {
        return state;
      }
      const anchorChanged = !sameCandidateAnchor(current.anchor, stateUpdate.anchor);
      const nextLimits = updateCandidateWindowLimits(state.windowLimits, limits ?? null);
      const limitsChanged = nextLimits !== state.windowLimits;
      const next: CandidateSnapshot = applyStateUpdate(current, stateUpdate, nativeRevision);
      const { hasContent, ...vis } = transitionVisibility(state, next, stateUpdate.immediate === true);
      const keepSurface = hasContent && next.candidates.length > 0;
      return {
        ...state,
        ...vis,
        windowLimits: nextLimits,
        hideGeneration: hasContent ? null : (hideGeneration ?? vis.hideGeneration),
        snapshot: next,
        pageLayout: next.candidates.length === 0 || limitsChanged ? null : state.pageLayout,
        appendedFrom: limitsChanged ? null : state.appendedFrom,
        preserveNavigation: keepSurface && (anchorChanged || limitsChanged) ? true : state.preserveNavigation,
        animatedHighlightNavigationId: keepSurface && anchorChanged ? null : state.animatedHighlightNavigationId,
      };
    }

    case "append": {
      const { batch } = action;
      const current = state.snapshot;
      if (batch.native_revision <= (current.native_revision ?? 0)) return state;
      if (current.native_revision === undefined && current.candidates.length === 0) {
        return state;
      }
      return {
        ...state,
        snapshot: {
          ...current,
          native_revision: batch.native_revision,
          candidates: [...current.candidates, ...batch.candidates],
        },
        appendedFrom: state.appendedFrom
          ?? (state.pageLayout?.candidates === current.candidates ? current.candidates : null),
        preserveNavigation: true,
      };
    }

    case "display_changed": {
      return {
        ...state,
        snapshot: state.snapshot.visible ? { ...state.snapshot } : state.snapshot,
        windowLimits: updateCandidateWindowLimits(state.windowLimits, action.limits),
        pageLayout: null,
        appendedFrom: null,
        preserveNavigation: state.snapshot.candidates.length > 0 ? true : state.preserveNavigation,
        cacheRevision: state.cacheRevision + 1,
      };
    }

    case "layout_computed": {
      const initial = candidateNavigationForLayout(state.snapshot, action.layout.starts, state.navigation, action.preserve);
      const canApplyIntents = state.snapshot.visible && state.snapshot.selectable && action.layout.starts.length >= 2 && state.pendingIntents.length > 0;
      const { navigation, animatedHighlightNavigationId } = canApplyIntents
        ? applyIntents(initial, action.layout.starts, state.snapshot.candidates, state.pendingIntents)
        : { navigation: initial, animatedHighlightNavigationId: null };
      return {
        ...state,
        pageLayout: action.layout,
        appendedFrom: null,
        preserveNavigation: false,
        navigation,
        pendingIntents: [],
        animatedHighlightNavigationId,
      };
    }

    case "intent": {
      if (!state.snapshot.visible || !state.snapshot.selectable) return state;
      if (state.pageLayout?.candidates !== state.snapshot.candidates || state.pageLayout.starts.length < 2) {
        return { ...state, pendingIntents: [...state.pendingIntents, action.intent] };
      }
      const { navigation, animatedHighlightNavigationId } = applyIntents(
        state.navigation,
        state.pageLayout.starts,
        state.snapshot.candidates,
        [action.intent],
      );
      if (navigation === state.navigation) return state;
      return { ...state, navigation, animatedHighlightNavigationId };
    }

    case "page_change": {
      if (
        !state.snapshot.selectable
        || state.pageLayout?.candidates !== state.snapshot.candidates
      ) {
        return state;
      }
      const pageCount = Math.max(state.pageLayout.starts.length - 1, 0);
      if (pageCount < 2) return state;
      const nextPageIndex = Math.min(Math.max(state.navigation.pageIndex + action.delta, 0), pageCount - 1);
      if (nextPageIndex === state.navigation.pageIndex) return state;
      return {
        ...state,
        animatedHighlightNavigationId: null,
        navigation: {
          ...state.navigation,
          pageIndex: nextPageIndex,
          selectedId: state.snapshot.candidates[state.pageLayout.starts[nextPageIndex]].id,
        },
      };
    }

    case "surface_applied": {
      if (state.phase === "hidden" && !hasVisibleContent(state.snapshot)) return state;
      if (state.phase !== "hidden" && state.activePresentation === action.presentation) return state;
      const entering = state.phase === "hidden";
      return {
        ...state,
        activePresentation: action.presentation,
        phase: entering ? "entering" : state.phase,
        hideGeneration: entering ? null : state.hideGeneration,
        exitedGeneration: entering ? null : state.exitedGeneration,
      };
    }

    case "finish_enter":
      return state.phase === "entering" ? { ...state, phase: "shown" } : state;

    case "finish_exit":
      if (state.phase !== "exiting") return state;
      return {
        ...state,
        phase: "hidden",
        activePresentation: null,
        exitedGeneration: state.hideGeneration,
        hideGeneration: null,
      };
  }
}
