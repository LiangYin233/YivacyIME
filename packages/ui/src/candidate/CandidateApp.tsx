import ChevronLeftRoundedIcon from "@mui/icons-material/ChevronLeftRounded";
import ChevronRightRoundedIcon from "@mui/icons-material/ChevronRightRounded";
import { useEffect, useLayoutEffect, useMemo, useReducer, useRef } from "react";
import { candidateAppearanceStyle } from "./appearance";
import { useCandidateAppearance } from "./useCandidateAppearance";
import {
  hasTauri,
  finishCandidateExit,
  getCandidateWindowLimits,
  selectCandidate,
  sendCandidateTimingMark,
  sendViewport,
  syncCandidateContentSize,
  watchCandidateTiming,
  subscribeCandidate,
  subscribeCandidateAnchor,
  subscribeCandidateDisplayChanged,
  subscribeCandidateHide,
  subscribeCandidateIntent,
  subscribeCandidateAppend,
  subscribeCandidateState,
} from "../ipc";
import {
  applyCandidateIntent,
  candidateNavigationForLayout,
  candidateListBudget,
  candidateLimitsContainAnchor,
  CandidateRowWidths,
  candidateRowKey,
  candidatePresentation,
  computePageStarts,
  DEFAULT_WINDOW_MAX_WIDTH,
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
  CANDIDATE_WINDOW_MAX_HEIGHT_PX,
} from "../runtimeContracts";
import type {
  CandidateAppendEvent,
  CandidateItem,
  CandidateIntent,
  CandidateSnapshot,
  CandidateStateEvent,
  CandidateStateUpdate,
  CandidateViewport,
  CandidateWindowLimits,
  ScreenRect,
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
  maxWindowWidth: DEFAULT_WINDOW_MAX_WIDTH,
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
  pendingState: CandidateStateEvent | null;
  pendingAppends: CandidateAppendEvent[];
  windowLimits: CandidateWindowLimits;
  limitsAnchor: ScreenRect | null;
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
  | { type: "state"; stateUpdate: CandidateStateUpdate; nativeRevision: number }
  | { type: "append"; batches: CandidateAppendEvent[] }
  | { type: "anchor"; anchor: ScreenRect; revision: number }
  | { type: "hide"; generation: number; nativeRevision: number }
  | { type: "display_changed" }
  | { type: "window_limits"; limits: CandidateWindowLimits | null; anchor: ScreenRect }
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
    limitsAnchor: null,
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
      if (state.pendingState && state.pendingState.native_revision > incomingRevision) {
        next = { ...next, ...state.pendingState.state, native_revision: state.pendingState.native_revision };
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
      const { stateUpdate, nativeRevision } = action;
      const current = state.snapshot;
      if (current.native_revision === undefined && current.candidates.length === 0) {
        if (!state.pendingState || state.pendingState.native_revision < nativeRevision) {
          return { ...state, pendingState: { state: stateUpdate, native_revision: nativeRevision } };
        }
        return state;
      }
      if (current.native_revision !== undefined && nativeRevision <= current.native_revision) return state;
      const next: CandidateSnapshot = { ...current, ...stateUpdate, native_revision: nativeRevision };
      return {
        ...state,
        ...transitionVisibility(state, next),
        snapshot: next,
        pageLayout: next.candidates.length === 0 ? null : state.pageLayout,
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

    case "anchor": {
      const current = state.snapshot;
      if (!current.visible || current.candidates.length === 0 || sameCandidateAnchor(current.anchor, action.anchor)) {
        return state;
      }
      return {
        ...state,
        snapshot: { ...current, anchor: action.anchor, native_revision: action.revision },
        animatedHighlightNavigationId: null,
        preserveNavigation: true,
        geometryEpoch: state.geometryEpoch + 1,
      };
    }

    case "hide": {
      const current = state.snapshot;
      if (current.native_revision !== undefined && action.nativeRevision < current.native_revision) return state;
      const next: CandidateSnapshot = current.visible
        ? { ...current, visible: false, selectable: false, native_revision: action.nativeRevision }
        : current;
      const vis = current.visible
        ? transitionVisibility(state, next)
        : {};
      return {
        ...state,
        ...vis,
        snapshot: next,
        hideGeneration: action.generation,
      };
    }

    case "display_changed": {
      return {
        ...state,
        snapshot: state.snapshot.visible ? { ...state.snapshot } : state.snapshot,
        windowLimits: { ...state.windowLimits, displayBounds: undefined },
        limitsAnchor: null,
        pageLayout: null,
        appendedFrom: null,
        preserveNavigation: state.snapshot.candidates.length > 0 ? true : state.preserveNavigation,
        cacheRevision: state.cacheRevision + 1,
        geometryEpoch: state.geometryEpoch + 1,
        appliedGeometryResetEpoch: state.appliedGeometryResetEpoch + 1,
      };
    }

    case "window_limits":
      return {
        ...state,
        windowLimits: updateCandidateWindowLimits(state.windowLimits, action.limits),
        limitsAnchor: action.anchor,
      };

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
function CandidateSurface({ presentation, selectable, onPageChange, animateHighlight = false }: {
  presentation: CandidatePresentation;
  selectable: boolean;
  onPageChange?: (delta: -1 | 1) => void;
  animateHighlight?: boolean;
}) {
  const { snapshot, starts, navigation, limits } = presentation;
  const page = snapshot.candidates.slice(...pageRange(starts, navigation.pageIndex));
  const maxWidth = Math.max(1, limits.maxWindowWidth - CANDIDATE_METRICS.framePaddingX);
  const listRef = useRef<HTMLDivElement>(null);
  const highlightRef = useRef<HTMLSpanElement>(null);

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
    <section className="candidate-surface" aria-label="候选窗口" style={{ minWidth: Math.min(CANDIDATE_SURFACE_MIN_WIDTH_PX, maxWidth), maxWidth }}>
      <div className="candidate-toolbar">
        <div ref={listRef} className={`candidate-list-wrap${animateHighlight ? " is-animating-highlight" : ""}`}>
          <span ref={highlightRef} className="candidate-highlight" aria-hidden="true" />
          <ol className="candidate-list">
            {page.map((item, index) => (
              <li
                key={item.id}
                data-candidate-id={item.id}
                className={`candidate-row${item.id === navigation.selectedId ? " selected" : ""}${selectable ? "" : " disabled"}`}
                style={page.length === 1 ? { maxWidth: candidateListBudget(limits.maxWindowWidth) } : undefined}
                aria-disabled={!selectable}
                onMouseDown={(event) => {
                  event.preventDefault();
                  if (selectable) selectCandidate(item.id, snapshot.snapshot_revision);
                }}
              >
                <span className="ordinal">{index + 1}.</span>
                <span className="text" title={item.text}>{item.text}</span>
                {item.annotation ? <span className="annotation">{item.annotation}</span> : null}
              </li>
            ))}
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
  const appearance = useCandidateAppearance();
  useEffect(() => watchCandidateTiming(), []);
  const [state, dispatch] = useReducer(candidateReducer, undefined, initialCandidateState);
  const {
    snapshot,
    windowLimits,
    limitsAnchor,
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
    pending: { geometry: CandidateWindowGeometry; presentation: CandidatePresentation } | null;
    applied: CandidateWindowGeometry | null;
  }>({ pending: null, applied: null });

  const limitsReady = !hasTauri
    || (limitsAnchor !== null && sameCandidateAnchor(limitsAnchor, snapshot.anchor))
    || candidateLimitsContainAnchor(windowLimits, snapshot.anchor);
  const pageStarts = pageLayout?.candidates === snapshot.candidates ? pageLayout.starts : [];
  const presentation = useMemo(
    () => limitsReady ? candidatePresentation(snapshot, pageLayout, windowLimits, navigation) : null,
    [snapshot, pageLayout, windowLimits, navigation, limitsReady],
  );
  const surfaceShown = phase !== "hidden";
  const entering = phase === "entering";
  const exiting = phase === "exiting";
  const presented = surfaceShown && !exiting && activePresentation === presentation;
  const displayedSelectable = presented && snapshot.selectable;
  const showActivePresentation = activePresentation !== null && (snapshot.visible || exiting);

  const measurementRows = useMemo(() => {
    const unique = new Map(snapshot.candidates.map((item) => [candidateRowKey(item), item]));
    return [...unique].filter(([key]) => !rowWidths.current.has(key));
    // Re-evaluate after display resets (`cacheRevision`) or layout fills `rowWidths`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot.candidates, cacheRevision, pageLayout]);

  useEffect(() => {
    const pendingAppends: CandidateAppendEvent[] = [];
    let appendTimer: number | null = null;
    const clearAppendTimer = () => {
      if (appendTimer !== null) {
        window.clearTimeout(appendTimer);
        appendTimer = null;
      }
    };
    const flushAppends = () => {
      appendTimer = null;
      if (pendingAppends.length === 0) return;
      dispatch({ type: "append", batches: pendingAppends.splice(0) });
    };
    const flushPendingAppends = () => {
      clearAppendTimer();
      flushAppends();
    };

    const unsubscribes = [
      subscribeCandidate((incoming) => {
        flushPendingAppends();
        lastViewport.current = null;
        dispatch({ type: "snapshot", snapshot: incoming });
        sendCandidateTimingMark("snapshot", incoming.native_revision);
      }),
      subscribeCandidateAppend(({ candidates, native_revision }) => {
        lastViewport.current = null;
        pendingAppends.push({ candidates, native_revision });
        sendCandidateTimingMark("snapshot", native_revision);
        if (appendTimer === null) appendTimer = window.setTimeout(flushAppends, 0);
      }),
      subscribeCandidateState(({ state: stateUpdate, native_revision }) => {
        flushPendingAppends();
        dispatch({ type: "state", stateUpdate, nativeRevision: native_revision });
      }),
      subscribeCandidateAnchor((anchor, revision) => {
        flushPendingAppends();
        dispatch({ type: "anchor", anchor, revision });
      }),
      subscribeCandidateHide((generation, nativeRevision) => {
        flushPendingAppends();
        dispatch({ type: "hide", generation, nativeRevision });
      }),
      subscribeCandidateIntent((intent) => {
        dispatch({ type: "intent", intent });
      }),
      ...(hasTauri
        ? [
            subscribeCandidateDisplayChanged(() => {
              rowWidths.current.clear();
              layoutWidths.current = { candidates: null, widths: [] };
              dispatch({ type: "display_changed" });
            }),
          ]
        : []),
    ];
    return () => {
      clearAppendTimer();
      for (const unsubscribe of unsubscribes) unsubscribe();
    };
  }, []);

  useEffect(() => {
    if (!snapshot.visible || !hasTauri) return;
    if (limitsAnchor && sameCandidateAnchor(limitsAnchor, snapshot.anchor)) return;
    if (candidateLimitsContainAnchor(windowLimits, snapshot.anchor)) return;
    let cancelled = false;
    void getCandidateWindowLimits(snapshot.anchor).then((limits) => {
      if (cancelled) return;
      dispatch({ type: "window_limits", limits, anchor: snapshot.anchor });
    });
    return () => { cancelled = true; };
    // `snapshot.anchor` properties capture the value without churning on cloned anchor wrappers.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot.visible, snapshot.anchor.left, snapshot.anchor.top, snapshot.anchor.right, snapshot.anchor.bottom, limitsAnchor, windowLimits]);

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
    const candidates = snapshot.candidates;
    if (candidates.length === 0) {
      layoutWidths.current = { candidates: null, widths: [] };
      return;
    }
    if (!limitsReady) return;
    const candidatesPerPage = appearance.candidates_per_page;
    if (
      pageLayout?.candidates === candidates
      && pageLayout.limits === windowLimits
      && pageLayout.candidatesPerPage === candidatesPerPage
    ) {
      return;
    }
    const fresh = new Map<string, number>();
    const measured = measureRowWidths(measureRef.current);
    measurementRows.forEach(([key], index) => fresh.set(key, measured[index] ?? 0));
    const widthOf = (item: CandidateItem) => {
      const key = candidateRowKey(item);
      return fresh.get(key) ?? rowWidths.current.get(key) ?? 0;
    };

    const previous = layoutWidths.current;
    const extendsPrevious = appendedFrom !== null
      && previous.candidates === appendedFrom
      && pageLayout?.candidates === appendedFrom
      && pageLayout.candidatesPerPage === candidatesPerPage;
    const kept = extendsPrevious ? previous.widths : [];
    const widths = kept.concat(candidates.slice(kept.length).map(widthOf));
    layoutWidths.current = { candidates, widths };
    for (const [key, width] of fresh) rowWidths.current.set(key, width);

    const budget = candidateListBudget(windowLimits.maxWindowWidth);
    const starts = extendsPrevious && pageLayout && pageLayout.limits === windowLimits
      ? extendPageStarts(pageLayout.starts, widths, budget, candidatesPerPage)
      : computePageStarts(widths, budget, candidatesPerPage);
    dispatch({
      type: "layout_computed",
      layout: { candidates, limits: windowLimits, candidatesPerPage, starts },
      preserve: preserveNavigation || pageLayout?.candidates === candidates,
    });
  }, [snapshot.candidates, windowLimits, limitsReady, appearance.candidates_per_page, pageLayout, appendedFrom, preserveNavigation, measurementRows]);

  // Invalidate cached native geometry when surface hides, resets, or moves anchor.
  useLayoutEffect(() => {
    if (geometryEpoch === 0) return;
    const resetApplied = appliedGeometryResetEpoch !== lastAppliedResetEpoch.current;
    lastAppliedResetEpoch.current = appliedGeometryResetEpoch;
    geometrySync.current = {
      pending: null,
      applied: resetApplied ? null : geometrySync.current.applied,
    };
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
    if (current.pending === null && sameCandidateWindowGeometry(current.applied, geometry)) {
      if (activePresentation !== presentation) dispatch({ type: "surface_applied", presentation });
      return;
    }
    if (current.pending !== null && sameCandidateWindowGeometry(current.pending.geometry, geometry)) {
      current.pending.presentation = presentation;
      return;
    }
    const request = { geometry, presentation };
    geometrySync.current = { ...current, pending: request };
    const result = hasTauri
      ? syncCandidateContentSize(geometry.width, geometry.height, snapshot)
      : Promise.resolve(true);
    void result.then((applied) => {
      const latest = geometrySync.current;
      if (latest.pending !== request) return;
      geometrySync.current = { pending: null, applied: applied ? geometry : latest.applied };
      if (applied) dispatch({ type: "surface_applied", presentation: request.presentation });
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

  const pageCount = Math.max(pageStarts.length - 1, 0);
  const [pageStart, pageEnd] = pageRange(pageStarts, navigation.pageIndex);

  // Report the viewport so the bridge can resolve numbered and Enter commits.
  useEffect(() => {
    if (!hasTauri || !snapshot.selectable || !presentation || !presented || pageCount === 0) return;
    const pageCandidates = snapshot.candidates.slice(pageStart, pageEnd);
    const selectedIndex =
      navigation.selectedId === null
        ? null
        : pageCandidates.findIndex((item) => item.id === navigation.selectedId);
    const viewport: CandidateViewport = {
      page_starts: pageStarts.slice(0, -1),
      navigation_id: navigation.navigationId,
      page_index: navigation.pageIndex,
      generation: snapshot.generation,
      seats: Array.from({ length: pageEnd - pageStart }, (_, offset) => pageStart + offset),
      selected_index: selectedIndex === null || selectedIndex < 0 ? null : selectedIndex,
    };
    const previous = lastViewport.current;
    if (previous && sameCandidateViewport(previous, viewport)) return;
    lastViewport.current = viewport;
    sendViewport(viewport);
    // The page span is derived from `pageStarts`, and the highlight from
    // `navigation.selectedId`, so both are listed through those values.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot, surfaceShown, activePresentation, presentation, navigation, pageCount, pageStart, pageEnd, pageStarts]);

  return (
    <>
      {showActivePresentation ? (
        <div
          style={candidateAppearanceStyle(appearance)}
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
            selectable={displayedSelectable}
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
            ...candidateAppearanceStyle(appearance),
            position: "fixed",
            left: -10000,
            top: 0,
            visibility: "hidden",
            pointerEvents: "none",
          }}
          aria-hidden="true"
        >
          <CandidateSurface presentation={presentation} selectable={false} />
        </div>
      ) : null}
      {/* Off-screen measurement: identical rows give exact pixel widths. */}
      <div className="candidate-measure" aria-hidden="true" ref={measureRef}>
        {measurementRows.map(([key, item]) => (
          <span className="candidate-row" key={key}>
            <span className="ordinal">7.</span>
            <span className="text">{item.text}</span>
            {item.annotation ? <span className="annotation">{item.annotation}</span> : null}
          </span>
        ))}
      </div>
    </>
  );
}
