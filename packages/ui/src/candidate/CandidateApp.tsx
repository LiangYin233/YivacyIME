import ChevronLeftRoundedIcon from "@mui/icons-material/ChevronLeftRounded";
import ChevronRightRoundedIcon from "@mui/icons-material/ChevronRightRounded";
import { useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState } from "react";
import {
  candidateAppearanceStyle,
  candidateTagKey,
  DEFAULT_CANDIDATE_UI,
  formatCandidateAnnotation,
} from "./appearance";
import { useCandidateAppearance, useCandidateTags, useSystemColorMode } from "./useCandidateAppearance";
import {
  hasTauri,
  finishCandidateExit,
  openCandidateMenu,
  selectCandidate,
  sendCandidateTimingMark,
  sendViewport,
  syncCandidateContentSize,
  watchCandidateTiming,
  subscribeCandidate,
  subscribeCandidateDisplayChanged,
  subscribeCandidateIntent,
  subscribeCandidateAppend,
  subscribeCandidateState,
} from "../ipc";
import {
  applyCandidateIntent,
  candidateNavigationForLayout,
  candidateListBudget,
  CandidateRowWidths,
  candidateRowKey,
  candidatePresentation,
  computePageStarts,
  computeVerticalPageStarts,
  extendPageStarts,
  measureRowWidths,
  pageRange,
  sameCandidateAnchor,
  sameCandidateViewport,
  sameCandidateWindowGeometry,
  updateCandidateWindowLimits,
  type CandidateNavigationState,
  type CandidatePageLayout,
  type CandidatePresentation,
  type CandidateWindowGeometry,
} from "./layout";
import {
  CANDIDATE_METRICS,
  CANDIDATE_SURFACE_MIN_WIDTH_PX,
  CANDIDATE_VERTICAL_SURFACE_MIN_WIDTH_PX,
  CANDIDATE_WINDOW_MAX_HEIGHT_PX,
} from "../runtimeContracts";
import type {
  CandidateAppendEvent,
  CandidateItem,
  CandidateIntent,
  CandidateSnapshot,
  CandidateStateEvent,
  CandidateStateUpdate,
  CandidateTagConfig,
  CandidateViewport,
  CandidateWindowLimits,
} from "../types";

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

/** How long the pointer rests on a candidate before its action menu opens. */
export const CANDIDATE_MENU_DWELL_MS = 500;

type CandidateAppState = {
  snapshot: CandidateSnapshot;
  pendingState: CandidateStateEvent | null;
  pendingAppends: CandidateAppendEvent[];
  windowLimits: CandidateWindowLimits;
  pageLayout: CandidatePageLayout | null;
  appendedFrom: CandidateItem[] | null;
  preserveNavigation: boolean;
  navigation: CandidateNavigationState;
  pendingIntents: CandidateIntent[];
  animatedHighlightNavigationId: number | null;
  cacheRevision: number;
  geometryEpoch: number;
  appliedGeometryResetEpoch: number;
  phase: SurfacePhase;
  hideGeneration: number | null;
  exitedGeneration: number | null;
  activePresentation: CandidatePresentation | null;
};

type CandidateAction =
  | { type: "snapshot"; snapshot: CandidateSnapshot }
  | {
      type: "state";
      stateUpdate: CandidateStateUpdate;
      nativeRevision: number;
      limits?: CandidateWindowLimits | null;
      hideGeneration?: number | null;
    }
  | { type: "append"; batches: CandidateAppendEvent[] }
  | { type: "display_changed"; limits: CandidateWindowLimits | null }
  | { type: "layout_computed"; layout: CandidatePageLayout; preserve: boolean }
  | { type: "intent"; intent: CandidateIntent }
  | { type: "page_change"; delta: -1 | 1 }
  | { type: "surface_applied"; presentation: CandidatePresentation }
  | { type: "finish_enter" }
  | { type: "finish_exit" };

function initialCandidateState(): CandidateAppState {
  return {
    snapshot: INITIAL_SNAPSHOT,
    pendingState: null,
    pendingAppends: [],
    windowLimits: hasTauri ? FALLBACK_WINDOW_LIMITS : DEFAULT_WINDOW_LIMITS,
    pageLayout: null,
    appendedFrom: null,
    preserveNavigation: false,
    navigation: { pageIndex: 0, selectedId: null, navigationId: 0 },
    pendingIntents: [],
    animatedHighlightNavigationId: null,
    cacheRevision: 0,
    geometryEpoch: 0,
    appliedGeometryResetEpoch: 0,
    phase: "hidden",
    hideGeneration: null,
    exitedGeneration: null,
    activePresentation: null,
  };
}

function hasVisibleContent(snapshot: CandidateSnapshot, phase: SurfacePhase): boolean {
  return snapshot.visible
    && (snapshot.candidates.length > 0 || (!snapshot.selectable && phase !== "hidden"));
}

function transitionVisibility(
  state: CandidateAppState,
  snapshot: CandidateSnapshot,
): Pick<CandidateAppState, "phase" | "hideGeneration" | "exitedGeneration" | "geometryEpoch" | "appliedGeometryResetEpoch"> {
  const hasContent = hasVisibleContent(snapshot, state.phase);
  const phase: SurfacePhase = hasContent
    ? (state.phase === "exiting" ? "shown" : state.phase)
    : (state.phase === "hidden" ? "hidden" : "exiting");
  return {
    phase,
    hideGeneration: hasContent ? null : state.hideGeneration,
    exitedGeneration: phase === "hidden" ? state.exitedGeneration : null,
    geometryEpoch: state.geometryEpoch + 1,
    appliedGeometryResetEpoch: hasContent
      ? state.appliedGeometryResetEpoch
      : state.appliedGeometryResetEpoch + 1,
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

function candidateReducer(state: CandidateAppState, action: CandidateAction): CandidateAppState {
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
      let next = incoming;
      const incomingRevision = incoming.native_revision ?? 0;
      let resolvedLimits = incoming.limits ?? null;
      let resolvedHideGen = incoming.hide_generation ?? null;
      if (state.pendingState && state.pendingState.native_revision > incomingRevision) {
        next = { ...next, ...state.pendingState.state, native_revision: state.pendingState.native_revision };
        if (state.pendingState.limits !== undefined && state.pendingState.limits !== null) {
          resolvedLimits = state.pendingState.limits;
        }
        if (state.pendingState.hide_generation !== undefined) {
          resolvedHideGen = state.pendingState.hide_generation;
        }
      }
      for (const append of state.pendingAppends) {
        if (append.native_revision > incomingRevision) {
          next = {
            ...next,
            native_revision: Math.max(next.native_revision ?? 0, append.native_revision),
            candidates: [...next.candidates, ...append.candidates],
          };
        }
      }
      const vis = transitionVisibility(state, next);
      const hasContent = hasVisibleContent(next, state.phase);
      const preserveNavigation = hasContent && next.candidates.length > 0 && !next.selectable && state.phase !== "hidden";
      return {
        ...state,
        ...vis,
        hideGeneration: hasContent ? null : (resolvedHideGen ?? vis.hideGeneration),
        windowLimits: updateCandidateWindowLimits(state.windowLimits, resolvedLimits),
        snapshot: next,
        pendingState: null,
        pendingAppends: [],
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
        if (!state.pendingState || state.pendingState.native_revision < nativeRevision) {
          return {
            ...state,
            pendingState: {
              state: stateUpdate,
              native_revision: nativeRevision,
              limits,
              hide_generation: hideGeneration,
            },
            windowLimits: updateCandidateWindowLimits(state.windowLimits, limits ?? null),
            hideGeneration: hideGeneration ?? state.hideGeneration,
          };
        }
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
      const next: CandidateSnapshot = { ...current, ...stateUpdate, native_revision: nativeRevision };
      const vis = transitionVisibility(state, next);
      const hasContent = hasVisibleContent(next, state.phase);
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
      let current = state.snapshot;
      let pendingAppends = state.pendingAppends;
      let appendedFrom = state.appendedFrom;
      let changed = false;
      for (const batch of action.batches) {
        if (batch.native_revision <= (current.native_revision ?? 0)) continue;
        if (current.native_revision === undefined && current.candidates.length === 0) {
          if (pendingAppends === state.pendingAppends) pendingAppends = [...pendingAppends];
          pendingAppends.push(batch);
          continue;
        }
        if (appendedFrom === null && state.pageLayout?.candidates === current.candidates) {
          appendedFrom = current.candidates;
        }
        current = {
          ...current,
          native_revision: batch.native_revision,
          candidates: [...current.candidates, ...batch.candidates],
        };
        changed = true;
      }
      if (!changed && pendingAppends === state.pendingAppends) return state;
      return {
        ...state,
        snapshot: current,
        pendingAppends,
        appendedFrom,
        preserveNavigation: changed ? true : state.preserveNavigation,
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
        geometryEpoch: state.geometryEpoch + 1,
        appliedGeometryResetEpoch: state.appliedGeometryResetEpoch + 1,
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
      if (state.phase === "hidden" && !hasVisibleContent(state.snapshot, state.phase)) return state;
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
        geometryEpoch: state.geometryEpoch + 1,
        appliedGeometryResetEpoch: state.appliedGeometryResetEpoch + 1,
      };
  }
}

/** Shared markup keeps the measured page identical to the displayed page. */
function CandidateSurface({ presentation, candidateTags, selectable, menuEnabled, onPageChange, animateHighlight = false }: {
  presentation: CandidatePresentation;
  candidateTags: CandidateTagConfig;
  selectable: boolean;
  menuEnabled: boolean;
  onPageChange?: (delta: -1 | 1) => void;
  animateHighlight?: boolean;
}) {
  const { snapshot, starts, navigation, limits, direction } = presentation;
  const page = snapshot.candidates.slice(...pageRange(starts, navigation.pageIndex));
  const maxWidth = Math.max(1, limits.maxWindowWidth - CANDIDATE_METRICS.framePaddingX);
  const minWidth = direction === "vertical" ? CANDIDATE_VERTICAL_SURFACE_MIN_WIDTH_PX : CANDIDATE_SURFACE_MIN_WIDTH_PX;
  const surfaceStyle = Number.isFinite(maxWidth)
    ? { minWidth: Math.min(minWidth, maxWidth), maxWidth }
    : { minWidth };
  const singleRowBudget = direction === "horizontal" && page.length === 1
    ? candidateListBudget(limits.maxWindowWidth)
    : Number.POSITIVE_INFINITY;
  const singleRowStyle = Number.isFinite(singleRowBudget) ? { maxWidth: singleRowBudget } : undefined;
  const listRef = useRef<HTMLDivElement>(null);
  const highlightRef = useRef<HTMLSpanElement>(null);
  const [hoveredId, setHoveredId] = useState<number | null>(null);

  // Resting the pointer on a candidate opens its action menu; leaving the row
  // or receiving a newer snapshot cancels the pending dwell. Correction
  // candidates stay untouched, so they never open one.
  useEffect(() => {
    const revision = snapshot.snapshot_revision;
    if (hoveredId === null || !selectable || !menuEnabled || revision === undefined) return;
    const item = snapshot.candidates.find((candidate) => candidate.id === hoveredId);
    if (!item || item.tags?.includes("correction")) return;
    const timer = window.setTimeout(() => {
      // The menu is centered on the card the pointer rests on, so the native
      // side receives that card's center in this window's CSS pixels.
      const row = listRef.current?.querySelector<HTMLElement>(
        `[data-candidate-id="${item.id}"]`,
      );
      if (!row) return;
      const bounds = row.getBoundingClientRect();
      openCandidateMenu({
        candidate_id: item.id,
        text: item.text,
        snapshot_revision: revision,
        actionable: item.actionable,
        user_entry: item.tags?.includes("user") ?? false,
        pinned: item.pinned === true,
        anchor_x: bounds.left + bounds.width / 2,
        anchor_y: bounds.top + bounds.height / 2,
      });
    }, CANDIDATE_MENU_DWELL_MS);
    return () => window.clearTimeout(timer);
  }, [hoveredId, selectable, menuEnabled, snapshot]);

  useLayoutEffect(() => {
    const list = listRef.current;
    const highlight = highlightRef.current;
    const selectedRow = navigation.selectedId === null
      ? null
      : Array.from(list?.querySelectorAll<HTMLElement>(".candidate-row") ?? [])
        .find((row) => Number(row.dataset.candidateId) === navigation.selectedId) ?? null;
    if (!selectedRow || !highlight) {
      if (highlight) highlight.style.opacity = "0";
      return;
    }

    // The list wrapper is the positioned offset parent. Offset metrics stay in
    // local CSS pixels while the whole surface plays its entrance scale animation.
    highlight.style.transform = `translate3d(${selectedRow.offsetLeft}px, ${selectedRow.offsetTop}px, 0)`;
    highlight.style.width = `${selectedRow.offsetWidth}px`;
    highlight.style.height = `${selectedRow.offsetHeight}px`;
    highlight.style.opacity = "1";
  }, [presentation, navigation.selectedId]);

  return (
    <section className="candidate-surface" data-layout={direction} aria-label="候选窗口" style={surfaceStyle}>
      <div className="candidate-toolbar">
        <div ref={listRef} className={`candidate-list-wrap${animateHighlight ? " is-animating-highlight" : ""}`}>
          <span ref={highlightRef} className="candidate-highlight" aria-hidden="true" />
          <ol className="candidate-list">
            {page.map((item, index) => {
              const annotation = formatCandidateAnnotation(item, candidateTags);
              return (
                <li
                  key={item.id}
                  data-candidate-id={item.id}
                  className={`candidate-row${item.id === navigation.selectedId ? " selected" : ""}${selectable ? "" : " disabled"}`}
                  style={singleRowStyle}
                  aria-disabled={!selectable}
                  onMouseDown={(event) => {
                    event.preventDefault();
                    if (selectable && event.button === 0) {
                      selectCandidate(item.id, snapshot.snapshot_revision);
                    }
                  }}
                  onMouseEnter={() => setHoveredId(item.id)}
                  onMouseLeave={() => setHoveredId((current) => (current === item.id ? null : current))}
                >
                  <span className="ordinal">{index + 1}.</span>
                  <span className="text" title={item.text}>{item.text}</span>
                  {annotation ? <span className="annotation">{annotation}</span> : null}
                </li>
              );
            })}
          </ol>
        </div>
        <div className="candidate-page-controls" role="group" aria-label="候选分页">
          <button
            type="button"
            className="candidate-page-button"
            aria-label="上一页"
            title="上一页"
            disabled={!selectable || !onPageChange || navigation.pageIndex <= 0}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => onPageChange?.(-1)}
          >
            <ChevronLeftRoundedIcon aria-hidden="true" fontSize="small" />
          </button>
          <span className="page-indicator">{`${navigation.pageIndex + 1} / ${starts.length - 1}`}</span>
          <button
            type="button"
            className="candidate-page-button"
            aria-label="下一页"
            title="下一页"
            disabled={!selectable || !onPageChange || navigation.pageIndex >= starts.length - 2}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => onPageChange?.(1)}
          >
            <ChevronRightRoundedIcon aria-hidden="true" fontSize="small" />
          </button>
        </div>
      </div>
    </section>
  );
}

export function CandidateApp() {
  const loadedAppearance = useCandidateAppearance();
  const appearance = loadedAppearance ?? DEFAULT_CANDIDATE_UI;
  const appearanceStyle = candidateAppearanceStyle(appearance, useSystemColorMode());
  const direction = loadedAppearance?.layout;
  const candidateTags = useCandidateTags();
  const menuEnabled = loadedAppearance?.candidate_menu_enabled ?? DEFAULT_CANDIDATE_UI.candidate_menu_enabled;
  const tagsKey = candidateTagKey(candidateTags);
  useEffect(() => watchCandidateTiming(), []);
  useEffect(() => {
    // WebView2 would otherwise show its own menu, which also takes the focus
    // the host application needs to keep composing.
    const suppress = (event: Event) => event.preventDefault();
    document.addEventListener("contextmenu", suppress);
    return () => document.removeEventListener("contextmenu", suppress);
  }, []);
  const [state, dispatch] = useReducer(candidateReducer, undefined, initialCandidateState);
  const {
    snapshot,
    windowLimits,
    pageLayout,
    appendedFrom,
    preserveNavigation,
    navigation,
    animatedHighlightNavigationId,
    cacheRevision,
    geometryEpoch,
    appliedGeometryResetEpoch,
    phase,
    exitedGeneration,
    activePresentation,
  } = state;

  const rowWidths = useRef(new CandidateRowWidths());
  const layoutWidths = useRef<{ candidates: CandidateItem[] | null; widths: number[] }>({
    candidates: null,
    widths: [],
  });
  const measureRef = useRef<HTMLDivElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);
  const lastViewport = useRef<CandidateViewport | null>(null);
  const lastAppliedResetEpoch = useRef(0);
  const geometrySync = useRef<{
    pending: { geometry: CandidateWindowGeometry; presentation: CandidatePresentation | null } | null;
    applied: CandidateWindowGeometry | null;
  }>({ pending: null, applied: null });

  const presentation = useMemo(
    () => pageLayout?.direction === direction
      ? candidatePresentation(snapshot, pageLayout, windowLimits, navigation) : null,
    [snapshot, pageLayout, windowLimits, navigation, direction],
  );
  const surfaceShown = phase !== "hidden";
  const entering = phase === "entering";
  const exiting = phase === "exiting";
  const presented = surfaceShown && !exiting && activePresentation === presentation;
  const displayedSelectable = presented && snapshot.selectable;
  const showActivePresentation = activePresentation !== null && (snapshot.visible || exiting);

  const measurementRows = useMemo(() => {
    if (direction !== "horizontal") return [];
    const unique = new Map(
      snapshot.candidates.map((item) => [candidateRowKey(item, candidateTags), item]),
    );
    return [...unique].filter(([key]) => !rowWidths.current.has(key));
    // Re-evaluate after display resets (`cacheRevision`) or layout fills `rowWidths`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot.candidates, cacheRevision, pageLayout, candidateTags, direction]);

  useEffect(() => {
    const unsubscribes = [
      subscribeCandidate((incoming) => {
        lastViewport.current = null;
        dispatch({ type: "snapshot", snapshot: incoming });
        sendCandidateTimingMark("snapshot", incoming.native_revision);
      }),
      subscribeCandidateAppend(({ candidates, native_revision }) => {
        lastViewport.current = null;
        dispatch({ type: "append", batches: [{ candidates, native_revision }] });
        sendCandidateTimingMark("snapshot", native_revision);
      }),
      subscribeCandidateState(({ state: stateUpdate, native_revision, limits, hide_generation }) => {
        dispatch({
          type: "state",
          stateUpdate,
          nativeRevision: native_revision,
          limits,
          hideGeneration: hide_generation,
        });
      }),
      subscribeCandidateIntent((intent) => {
        dispatch({ type: "intent", intent });
      }),
      ...(hasTauri
        ? [
            subscribeCandidateDisplayChanged((limits) => {
              rowWidths.current.clear();
              layoutWidths.current = { candidates: null, widths: [] };
              dispatch({ type: "display_changed", limits });
            }),
          ]
        : []),
    ];
    return () => {
      for (const unsubscribe of unsubscribes) unsubscribe();
    };
  }, []);

  useEffect(() => {
    if (phase !== "exiting") return;
    const timer = window.setTimeout(() => dispatch({ type: "finish_exit" }), appearance.exit_ms + 60);
    return () => window.clearTimeout(timer);
  }, [phase, appearance.exit_ms]);

  useEffect(() => {
    if (phase === "hidden" && exitedGeneration !== null) {
      finishCandidateExit(exitedGeneration);
    }
  }, [phase, exitedGeneration]);

  useEffect(() => {
    if (phase !== "entering") return;
    let cancelled = false;
    let second = 0;
    const revision = activePresentation?.snapshot.native_revision;
    const first = window.requestAnimationFrame(() => {
      if (cancelled) return;
      second = window.requestAnimationFrame(() => {
        if (!cancelled) sendCandidateTimingMark("first_frame", revision);
      });
    });
    return () => {
      cancelled = true;
      window.cancelAnimationFrame(first);
      window.cancelAnimationFrame(second);
    };
    // Trigger once per transition into `entering`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [phase]);

  // Measure uncached rows and paginate to fit the display work area.
  useLayoutEffect(() => {
    if (!direction) return;
    const candidates = snapshot.candidates;
    if (candidates.length === 0) {
      layoutWidths.current = { candidates: null, widths: [] };
      return;
    }
    const candidatesPerPage = appearance.candidates_per_page;
    if (
      pageLayout?.candidates === candidates
      && pageLayout.limits === windowLimits
      && pageLayout.direction === direction
      && pageLayout.candidatesPerPage === candidatesPerPage
      && pageLayout.tagsKey === tagsKey
    ) {
      return;
    }
    let starts: number[];
    if (direction === "vertical") {
      starts = computeVerticalPageStarts(candidates.length, windowLimits.maxWindowHeight, candidatesPerPage);
    } else {
      const fresh = new Map<string, number>();
      const measured = measureRowWidths(measureRef.current);
      measurementRows.forEach(([key], index) => fresh.set(key, measured[index] ?? 0));
      const widthOf = (item: CandidateItem) => {
        const key = candidateRowKey(item, candidateTags);
        return fresh.get(key) ?? rowWidths.current.get(key) ?? 0;
      };

      const previous = layoutWidths.current;
      const extendsPrevious = appendedFrom !== null
        && previous.candidates === appendedFrom
        && pageLayout?.candidates === appendedFrom
        && pageLayout.direction === "horizontal"
        && pageLayout.candidatesPerPage === candidatesPerPage
        && pageLayout.tagsKey === tagsKey;
      const kept = extendsPrevious ? previous.widths : [];
      const widths = kept.concat(candidates.slice(kept.length).map(widthOf));
      layoutWidths.current = { candidates, widths };
      for (const [key, width] of fresh) rowWidths.current.set(key, width);

      const budget = candidateListBudget(windowLimits.maxWindowWidth);
      starts = extendsPrevious && pageLayout.limits === windowLimits
        ? extendPageStarts(pageLayout.starts, widths, budget, candidatesPerPage)
        : computePageStarts(widths, budget, candidatesPerPage);
    }
    dispatch({
      type: "layout_computed",
      layout: { candidates, limits: windowLimits, direction, candidatesPerPage, tagsKey, starts },
      preserve: preserveNavigation || pageLayout?.candidates === candidates,
    });
  }, [snapshot.candidates, windowLimits, appearance.candidates_per_page, pageLayout, appendedFrom, preserveNavigation, measurementRows, candidateTags, tagsKey, direction]);

  // Invalidate cached native geometry when surface hides, resets, or moves anchor.
  useLayoutEffect(() => {
    if (geometryEpoch === 0) return;
    const resetApplied = appliedGeometryResetEpoch !== lastAppliedResetEpoch.current;
    lastAppliedResetEpoch.current = appliedGeometryResetEpoch;
    const current = geometrySync.current;
    if (current.pending) current.pending.presentation = null;
    if (resetApplied) current.applied = null;
  }, [geometryEpoch, appliedGeometryResetEpoch]);

  const syncGeometry = useRef(() => {});
  syncGeometry.current = () => {
    const frame = stageRef.current;
    if (!frame || !presentation) return;
    const bounds = frame.getBoundingClientRect();
    const geometry: CandidateWindowGeometry = {
      width: Math.ceil(bounds.width),
      height: Math.ceil(bounds.height),
      anchor: snapshot.anchor,
      limits: windowLimits,
    };
    const current = geometrySync.current;
    // Keep the request in flight even when its presentation is superseded.
    // All resize calls mutate the same native window.
    if (current.pending) {
      current.pending.presentation = current.pending.presentation
        && sameCandidateWindowGeometry(current.pending.geometry, geometry) ? presentation : null;
      return;
    }
    if (sameCandidateWindowGeometry(current.applied, geometry)) {
      if (activePresentation !== presentation) dispatch({ type: "surface_applied", presentation });
      return;
    }
    current.pending = { geometry, presentation };
    const request = current.pending;
    const result = hasTauri
      ? syncCandidateContentSize(geometry.width, geometry.height, snapshot)
      : Promise.resolve(true);
    void result.then((applied) => {
      current.pending = null;
      if (request.presentation === null) {
        if (applied) current.applied = null;
        syncGeometry.current();
        return;
      }
      if (applied) {
        current.applied = geometry;
        dispatch({ type: "surface_applied", presentation: request.presentation });
      }
    });
  };

  const hasStage = presentation !== null;
  useLayoutEffect(() => {
    const frame = stageRef.current;
    if (!hasStage || !frame) return;
    const observer = new ResizeObserver(() => syncGeometry.current());
    observer.observe(frame);
    return () => observer.disconnect();
  }, [hasStage]);

  useLayoutEffect(() => {
    if (presentation) syncGeometry.current();
  }, [snapshot, presentation, windowLimits]);

  // Report the viewport so the bridge can resolve numbered and Enter commits.
  useEffect(() => {
    if (!hasTauri || !presented || !presentation?.snapshot.selectable) return;
    const { snapshot, starts, navigation } = presentation;
    const pageCandidates = snapshot.candidates.slice(...pageRange(starts, navigation.pageIndex));
    const selectedIndex = pageCandidates.findIndex((item) => item.id === navigation.selectedId);
    const viewport: CandidateViewport = {
      page_starts: starts.slice(0, -1),
      navigation_id: navigation.navigationId,
      page_index: navigation.pageIndex,
      generation: snapshot.generation,
      selected_index: selectedIndex < 0 ? null : selectedIndex,
    };
    const previous = lastViewport.current;
    if (previous && sameCandidateViewport(previous, viewport)) return;
    lastViewport.current = viewport;
    sendViewport(viewport);
  }, [presentation, presented]);

  return (
    <>
      {showActivePresentation ? (
        <div
          style={appearanceStyle}
          className={`candidate-frame${surfaceShown && entering ? " candidate-entering" : ""}${exiting ? " candidate-exiting" : ""}`}
          onAnimationEnd={(event) => {
            if (event.animationName === "candidate-frame-enter") {
              sendCandidateTimingMark("enter_end", activePresentation.snapshot.native_revision);
              dispatch({ type: "finish_enter" });
            }
            if (event.animationName === "candidate-frame-exit") {
              dispatch({ type: "finish_exit" });
            }
          }}
        >
          <CandidateSurface
            presentation={activePresentation}
            candidateTags={candidateTags}
            selectable={displayedSelectable}
            menuEnabled={menuEnabled}
            onPageChange={(delta) => dispatch({ type: "page_change", delta })}
            animateHighlight={presented && animatedHighlightNavigationId === activePresentation.navigation.navigationId}
          />
        </div>
      ) : null}
      {presentation ? (
        <div
          ref={stageRef}
          className="candidate-frame candidate-stage"
          style={{
            ...appearanceStyle,
            position: "fixed",
            left: -10000,
            top: 0,
            visibility: "hidden",
            pointerEvents: "none",
          }}
          aria-hidden="true"
        >
          <CandidateSurface presentation={presentation} candidateTags={candidateTags} selectable={false} menuEnabled={false} />
        </div>
      ) : null}
      {/* Off-screen measurement: identical rows give exact pixel widths. */}
      <div className="candidate-measure" aria-hidden="true" ref={measureRef}>
        {measurementRows.map(([key, item]) => {
          const annotation = formatCandidateAnnotation(item, candidateTags);
          return (
            <span className="candidate-row" key={key}>
              <span className="ordinal">7.</span>
              <span className="text">{item.text}</span>
              {annotation ? <span className="annotation">{annotation}</span> : null}
            </span>
          );
        })}
      </div>
    </>
  );
}
