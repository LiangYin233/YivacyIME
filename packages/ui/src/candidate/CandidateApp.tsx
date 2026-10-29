import { listen } from "@tauri-apps/api/event";
import ChevronLeftRoundedIcon from "@mui/icons-material/ChevronLeftRounded";
import ChevronRightRoundedIcon from "@mui/icons-material/ChevronRightRounded";
import { DEFAULT_CANDIDATE_UI, candidateAppearanceStyle } from "./appearance";
import { invokeSettings } from "../ipc";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  hasTauri,
  finishCandidateExit,
  getCandidateWindowLimits,
  sendCandidate,
  sendCandidateTimingMark,
  sendViewport,
  watchCandidateTiming,
  subscribeCandidate,
  subscribeCandidateAnchor,
  subscribeCandidateDisplayChanged,
  subscribeCandidateHide,
  subscribeCandidateIntent,
  syncCandidateContentSize,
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
  CANDIDATE_FRAME_PADDING_X,
  computePageStarts,
  DEFAULT_WINDOW_MAX_WIDTH,
  extendPageStarts,
  measureRowWidths,
  pageRange,
  sameCandidateWindowGeometry,
  sameCandidateAnchor,
  updateCandidateWindowLimits,
  type CandidateNavigationState,
  type CandidatePageLayout,
  type CandidatePresentation,
  type CandidateWindowGeometry,
} from "./layout";
import type { CandidateItem, CandidateUiConfig, CandidateIntent, CandidateSnapshot, CandidateStateUpdate, CandidateViewport, CandidateWindowLimits } from "../types";

// `visible` permits presentation. The native window opens only after this
// surface has measured a nonempty page and synchronized its content size.
const INITIAL_SNAPSHOT: CandidateSnapshot = {
  selected_id: null,
  visible: false,
  selectable: false,
  anchor: { left: 0, top: 0, right: 0, bottom: 0 },
  candidates: [],
};
const DEFAULT_WINDOW_LIMITS: CandidateWindowLimits = {
  maxWindowWidth: DEFAULT_WINDOW_MAX_WIDTH,
  maxWindowHeight: 360,
};
// A compact fallback keeps the initial page usable when native display
// metrics are unavailable. Native geometry still clamps to the
// actual work area.
const FALLBACK_WINDOW_LIMITS: CandidateWindowLimits = {
  maxWindowWidth: 320,
  maxWindowHeight: 360,
};


/** Shared markup keeps the measured page identical to the displayed page. */
function CandidateSurface({ presentation, selectable, onPageChange, animateHighlight = false }: {
  presentation: CandidatePresentation;
  selectable: boolean;
  onPageChange?: (delta: -1 | 1) => void;
  animateHighlight?: boolean;
}) {
  const { snapshot, starts, navigation, limits } = presentation;
  const page = snapshot.candidates.slice(...pageRange(starts, navigation.pageIndex));
  const maxWidth = Math.max(1, limits.maxWindowWidth - CANDIDATE_FRAME_PADDING_X);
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
    <section className="candidate-surface" aria-label="候选窗口" style={{ minWidth: Math.min(280, maxWidth), maxWidth }}>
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
                  if (selectable) sendCandidate({ type: "select", candidate_id: item.id });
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
  const [appearance, setAppearance] = useState<CandidateUiConfig>(DEFAULT_CANDIDATE_UI);
  const appearanceRef = useRef(appearance);
  appearanceRef.current = appearance;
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
  useEffect(() => watchCandidateTiming(), []);
  const [snapshot, setSnapshot] = useState<CandidateSnapshot>(INITIAL_SNAPSHOT);
  const [exiting, setExiting] = useState(false);
  const [activePresentation, setActivePresentation] = useState<CandidatePresentation | null>(null);
  const [surfaceShown, setSurfaceShown] = useState(false);
  const [entering, setEntering] = useState(false);
  const [windowLimits, setWindowLimits] = useState<CandidateWindowLimits>(
    hasTauri ? FALLBACK_WINDOW_LIMITS : DEFAULT_WINDOW_LIMITS,
  );
  const [limitsAnchor, setLimitsAnchor] = useState<CandidateSnapshot["anchor"] | null>(null);
  const [pageLayout, setPageLayout] = useState<CandidatePageLayout | null>(null);
  const [navigation, setNavigation] = useState<CandidateNavigationState>({ pageIndex: 0, selectedId: null, navigationId: 0 });
  const lastViewport = useRef<CandidateViewport | null>(null);
  const pendingState = useRef<{ state: CandidateStateUpdate; native_revision: number } | null>(null);
  const [animatedHighlightNavigationId, setAnimatedHighlightNavigationId] = useState<number | null>(null);
  const { pageIndex, selectedId, navigationId } = navigation;
  const pendingIntents = useRef<CandidateIntent[]>([]);
  const pendingAppends = useRef<Array<{candidates: CandidateSnapshot["candidates"]; native_revision: number}>>([]);
  const [intentEpoch, setIntentEpoch] = useState(0);
  const stageRef = useRef<HTMLDivElement>(null);
  const measureRef = useRef<HTMLDivElement>(null);
  const rowWidths = useRef(new CandidateRowWidths());
  const [measurementEpoch, setMeasurementEpoch] = useState(0);
  const measurementRows = useMemo(() => {
    const unique = new Map(snapshot.candidates.map((item) => [candidateRowKey(item), item]));
    return [...unique].filter(([key]) => !rowWidths.current.has(key));
  }, [snapshot.candidates, measurementEpoch]);
  /** Row widths of the list the last pagination covered, aligned by index. */
  const layoutWidths = useRef<{
    candidates: CandidateSnapshot["candidates"] | null;
    widths: number[];
  }>({ candidates: null, widths: [] });
  /**
   * The list the current pagination was measured from, while appends only add
   * rows after it. A replacement leaves this behind, so the next layout
   * re-measures instead of extending a list that no longer matches.
   */
  const appendedFrom = useRef<CandidateSnapshot["candidates"] | null>(null);
  const latestLimitsRequest = useRef(0);
  const visibilityTransition = useRef(0);
  const exitTimer = useRef<number | null>(null);
  const shownRef = useRef(false);
  const exitActiveRef = useRef(false);
  const preservedNavigationSnapshot = useRef<CandidateSnapshot | null>(null);
  const hideGeneration = useRef<number | null>(null);
  const appendFlush = useRef<number | null>(null);
  const geometrySync = useRef<{
    version: number;
    pending: CandidateWindowGeometry | null;
    pendingPresentation: CandidatePresentation | null;
    applied: CandidateWindowGeometry | null;
  }>({ version: 0, pending: null, pendingPresentation: null, applied: null });
  const limitsReady = !hasTauri || (limitsAnchor !== null && sameCandidateAnchor(limitsAnchor, snapshot.anchor)) || candidateLimitsContainAnchor(windowLimits, snapshot.anchor);
  const pageStarts = pageLayout?.candidates === snapshot.candidates ? pageLayout.starts : [];
  const presentation = useMemo(
    () => limitsReady ? candidatePresentation(snapshot, pageLayout, windowLimits, navigation) : null,
    [snapshot, pageLayout, windowLimits, navigation, limitsReady],
  );
  const displayedSelectable = surfaceShown && !exiting && activePresentation === presentation && snapshot.selectable;
  const showActivePresentation = activePresentation !== null && (snapshot.visible || exiting);

  // The latest view state for the intent listeners, which are subscribed once.
  // A render never rewinds it: rows merged from a tail batch outrank the older
  // snapshot the render started from.
  const snapshotRef = useRef(snapshot);
  if ((snapshotRef.current.native_revision ?? 0) <= (snapshot.native_revision ?? 0)) {
    snapshotRef.current = snapshot;
  }

  const clearExitTimer = () => {
    if (exitTimer.current !== null) {
      window.clearTimeout(exitTimer.current);
      exitTimer.current = null;
    }
  };

  /** Whether a snapshot leaves something on screen, either rows or a fade-out. */
  const showsSurface = (candidate: CandidateSnapshot) =>
    candidate.visible
    && (candidate.candidates.length > 0 || (!candidate.selectable && shownRef.current));

  /**
   * Drops the size report in flight and, unless the window still shows that
   * geometry, the geometry it applied.
   *
   * Only a tail append leaves a report in place, so a pending report always
   * measured the current layout generation.
   */
  const invalidateGeometry = (keepApplied: boolean) => {
    const geometry = geometrySync.current;
    geometrySync.current = {
      version: geometry.version + 1,
      pending: null,
      pendingPresentation: null,
      applied: keepApplied ? geometry.applied : null,
    };
  };

  const finishExit = () => {
    if (!exitActiveRef.current) return;
    clearExitTimer();
    ++visibilityTransition.current;
    exitActiveRef.current = false;
    shownRef.current = false;
    // A hidden window no longer carries any applied geometry: the next shown
    // page must report its size again even when it measures identically.
    invalidateGeometry(false);
    setExiting(false);
    setActivePresentation(null);
    setSurfaceShown(false);
    if (hideGeneration.current !== null) finishCandidateExit(hideGeneration.current);
    hideGeneration.current = null;
  };

  useEffect(() => {
    const applySnapshot = (incoming: CandidateSnapshot) => {
      // An initial invoke response can arrive after newer native events.
      if (incoming.native_revision !== undefined && snapshotRef.current.native_revision !== undefined
          && incoming.native_revision <= snapshotRef.current.native_revision) return;
      let next = incoming;
      const incomingRevision = incoming.native_revision ?? 0;
      const queuedState = pendingState.current;
      if (queuedState && queuedState.native_revision > (next.native_revision ?? 0)) {
        next = { ...next, ...queuedState.state, native_revision: queuedState.native_revision };
      }
      pendingState.current = null;
      for (const append of pendingAppends.current.splice(0)) {
        if (append.native_revision > incomingRevision) {
          next = {
            ...next,
            native_revision: Math.max(next.native_revision ?? 0, append.native_revision),
            candidates: [...next.candidates, ...append.candidates],
          };
        }
      }
      latestLimitsRequest.current += 1;
      pendingIntents.current = [];
      setAnimatedHighlightNavigationId(null);
      setNavigation((current) => ({ ...current, navigationId: 0 }));
      const hasContent = showsSurface(next);
      lastViewport.current = null;
      // The replaced list ends any append chain and every report in flight.
      appendedFrom.current = null;
      if (hasContent && next.candidates.length > 0 && !next.selectable && shownRef.current) {
        preservedNavigationSnapshot.current = next;
      }
      if (hasContent) {
        clearExitTimer();
        ++visibilityTransition.current;
        exitActiveRef.current = false;
        setExiting(false);
      }
      invalidateGeometry(hasContent);
      if (!hasContent) {
        if (shownRef.current) {
          clearExitTimer();
          const transition = ++visibilityTransition.current;
          exitActiveRef.current = true;
          setExiting(true);
          exitTimer.current = window.setTimeout(() => {
            if (visibilityTransition.current !== transition || !exitActiveRef.current) return;
            finishExit();
          }, appearanceRef.current.exit_ms + 60);
        }
        setEntering(false);
      }
      snapshotRef.current = next;
      setSnapshot(next);
      sendCandidateTimingMark("snapshot", next.native_revision);
    };

    const applyState = (state: CandidateStateUpdate, nativeRevision: number) => {
      const current = snapshotRef.current;
      if (current.native_revision === undefined && current.candidates.length === 0) {
        if (!pendingState.current || pendingState.current.native_revision < nativeRevision) {
          pendingState.current = { state, native_revision: nativeRevision };
        }
        return;
      }
      if (current.native_revision !== undefined && nativeRevision <= current.native_revision) return;
      const anchorChanged = !sameCandidateAnchor(current.anchor, state.anchor);
      if (anchorChanged) latestLimitsRequest.current += 1;
      const next = { ...current, ...state, native_revision: nativeRevision };
      if (preservedNavigationSnapshot.current?.candidates === current.candidates) {
        preservedNavigationSnapshot.current = next;
      }
      const hasContent = showsSurface(next);
      // Metadata and anchor changes close the layout generation, so a report
      // measured before them can no longer describe the page.
      invalidateGeometry(hasContent);
      if (hasContent) {
        clearExitTimer();
        ++visibilityTransition.current;
        exitActiveRef.current = false;
        hideGeneration.current = null;
        setExiting(false);
      } else {
        if (shownRef.current) {
          clearExitTimer();
          const transition = ++visibilityTransition.current;
          exitActiveRef.current = true;
          setExiting(true);
          exitTimer.current = window.setTimeout(() => {
            if (visibilityTransition.current !== transition || !exitActiveRef.current) return;
            finishExit();
          }, appearanceRef.current.exit_ms + 60);
          setEntering(false);
        }
      }
      snapshotRef.current = next;
      setSnapshot(next);
    };

    /** Renders the rows merged by consecutive tail batches in one pass. */
    const flushAppends = () => {
      appendFlush.current = null;
      setSnapshot(snapshotRef.current);
    };

    const unsubscribeSnapshot = subscribeCandidate(applySnapshot);
    const unsubscribeAppend = subscribeCandidateAppend(({candidates, native_revision}) => {
      const current = snapshotRef.current;
      if (native_revision <= (current.native_revision ?? 0)) return;
      if (current.native_revision === undefined && current.candidates.length === 0) {
        pendingAppends.current.push({candidates, native_revision});
        return;
      }
      const next = {...current, native_revision, candidates: [...current.candidates, ...candidates]};
      lastViewport.current = null;
      // The appended rows extend the list the current pages were measured from,
      // so pagination can reuse those breaks instead of re-measuring the list.
      if (layoutWidths.current.candidates === current.candidates) {
        appendedFrom.current = current.candidates;
      }
      preservedNavigationSnapshot.current = next;
      snapshotRef.current = next;
      sendCandidateTimingMark("snapshot", native_revision);
      if (appendFlush.current === null) appendFlush.current = window.setTimeout(flushAppends, 0);
    });
    const unsubscribeState = subscribeCandidateState(({state, native_revision}) => {
      applyState(state, native_revision);
    });
    const unsubscribeAnchor = subscribeCandidateAnchor((anchor, revision) => {
      const current = snapshotRef.current;
      if (!current.visible || current.candidates.length === 0) return;
      if (sameCandidateAnchor(current.anchor, anchor)) return;
      latestLimitsRequest.current += 1;
      const next = { ...current, anchor, native_revision: revision };
      setAnimatedHighlightNavigationId(null);
      preservedNavigationSnapshot.current = next;
      snapshotRef.current = next;
      invalidateGeometry(true);
      setSnapshot(next);
    });
    const unsubscribeHide = subscribeCandidateHide((generation, nativeRevision) => {
      const current = snapshotRef.current;
      if (current.native_revision !== undefined && nativeRevision < current.native_revision) return;
      hideGeneration.current = generation;
      if (!current.visible) return;
      applyState({ ...current, visible: false, selectable: false }, nativeRevision);
    });
    return () => {
      unsubscribeSnapshot();
      unsubscribeAppend();
      unsubscribeState();
      unsubscribeAnchor();
      unsubscribeHide();
      clearExitTimer();
      if (appendFlush.current !== null) {
        window.clearTimeout(appendFlush.current);
        appendFlush.current = null;
      }
    };
  }, []);

  useEffect(() => {
    if (!snapshot.visible || !hasTauri) return;
    if (limitsAnchor && sameCandidateAnchor(limitsAnchor, snapshot.anchor)) return;
    if (candidateLimitsContainAnchor(windowLimits, snapshot.anchor)) return;
    const request = latestLimitsRequest.current;
    void getCandidateWindowLimits(snapshot.anchor).then((limits) => {
      if (request !== latestLimitsRequest.current) return;
      setWindowLimits((current) => updateCandidateWindowLimits(current, limits));
      setLimitsAnchor(snapshot.anchor);
    });
  }, [snapshot]);

  useEffect(() => {
    if (!hasTauri) return;
    return subscribeCandidateDisplayChanged(() => {
      latestLimitsRequest.current += 1;
      // Scale factor and monitor geometry change the rendered row widths, so
      // every cached measurement and the size the window applied are void.
      rowWidths.current.clear();
      layoutWidths.current = { candidates: null, widths: [] };
      setMeasurementEpoch((epoch) => epoch + 1);
      setWindowLimits((current) => ({ ...current, displayBounds: undefined }));
      setLimitsAnchor(null);
      invalidateGeometry(false);
      const current = snapshotRef.current;
      if (current.visible) {
        const next = { ...current };
        snapshotRef.current = next;
        setSnapshot(next);
      }
    });
  }, []);

  // Measure every row and break pages to fit the anchor display's work area.
  useLayoutEffect(() => {
    setAnimatedHighlightNavigationId(null);
    const candidates = snapshot.candidates;
    if (candidates.length === 0) {
      setPageLayout(null);
      preservedNavigationSnapshot.current = null;
      layoutWidths.current = { candidates: null, widths: [] };
      setNavigation({ pageIndex: 0, selectedId: null, navigationId: 0 });
      return;
    }
    if (!limitsReady) return;
    const candidatesPerPage = appearance.candidates_per_page;
    if (pageLayout?.candidates === candidates
        && pageLayout.limits === windowLimits
        && pageLayout.candidatesPerPage === candidatesPerPage) return;
    const preserveNavigation = preservedNavigationSnapshot.current === snapshot
      || pageLayout?.candidates === candidates;
    if (preserveNavigation) preservedNavigationSnapshot.current = null;

    // Only rows no earlier composition measured need a hidden measurement row.
    const fresh = new Map<string, number>();
    const measured = measureRowWidths(measureRef.current);
    measurementRows.forEach(([key], index) => fresh.set(key, measured[index] ?? 0));
    const widthOf = (item: CandidateItem) => {
      const key = candidateRowKey(item);
      return fresh.get(key) ?? rowWidths.current.get(key) ?? 0;
    };

    const previous = layoutWidths.current;
    const extendsPrevious = appendedFrom.current !== null
      && previous.candidates === appendedFrom.current
      && pageLayout?.candidates === appendedFrom.current
      && pageLayout.candidatesPerPage === candidatesPerPage;
    const kept = extendsPrevious ? previous.widths : [];
    const widths = kept.concat(candidates.slice(kept.length).map(widthOf));
    layoutWidths.current = { candidates, widths };
    // Store the measurements after the widths are read, so filling the cache
    // can never shorten the page it is about to paginate.
    for (const [key, width] of fresh) rowWidths.current.set(key, width);
    if (fresh.size > 0) setMeasurementEpoch((epoch) => epoch + 1);

    const budget = candidateListBudget(windowLimits.maxWindowWidth);
    const starts = extendsPrevious && pageLayout && pageLayout.limits === windowLimits
      ? extendPageStarts(pageLayout.starts, widths, budget, candidatesPerPage)
      : computePageStarts(widths, budget, candidatesPerPage);
    setPageLayout({ candidates, limits: windowLimits, candidatesPerPage, starts });
    const nextNavigation = candidateNavigationForLayout(snapshot, starts, navigation, preserveNavigation);
    setNavigation(nextNavigation);
  }, [snapshot.candidates, snapshot.visible, snapshot.selected_id, windowLimits, limitsReady, appearance.candidates_per_page]);

  // Resize from the current page so both dimensions track changed content.
  useLayoutEffect(() => {
    if (!presentation) return;
    const frame = stageRef.current;
    if (!frame) return;
    const sync = () => {
      const bounds = frame.getBoundingClientRect();
      const geometry: CandidateWindowGeometry = {
        width: Math.ceil(bounds.width),
        height: Math.ceil(bounds.height),
        anchor: snapshot.anchor,
        limits: windowLimits,
      };
      const current = geometrySync.current;
      if (current.pending === null && sameCandidateWindowGeometry(current.applied, geometry)) {
        setActivePresentation(presentation);
        return;
      }
      if (current.pending !== null && sameCandidateWindowGeometry(current.pending, geometry)) {
        // Only a tail append leaves a report in flight, and it re-paginates
        // without moving the rows this page shows.
        geometrySync.current = { ...current, pendingPresentation: presentation };
        return;
      }

      const version = current.version + 1;
      geometrySync.current = {
        ...current,
        version,
        pending: geometry,
        pendingPresentation: presentation,
      };
      const result = hasTauri
        ? syncCandidateContentSize(geometry.width, geometry.height, snapshot)
        : Promise.resolve(true);
      void result.then((applied) => {
        const latest = geometrySync.current;
        if (latest.version !== version) return;
        const nextPresentation = latest.pendingPresentation ?? presentation;
        geometrySync.current = {
          version,
          pending: null,
          pendingPresentation: null,
          applied: applied ? geometry : latest.applied,
        };
        if (applied) {
          const wasShown = shownRef.current;
          setActivePresentation(nextPresentation);
          if (!wasShown) {
            clearExitTimer();
            ++visibilityTransition.current;
            exitActiveRef.current = false;
            shownRef.current = true;
            hideGeneration.current = null;
            setExiting(false);
            setSurfaceShown(true);
            setEntering(true);
            // Two frames are the earliest point the WebView can have painted.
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

  const pageCount = Math.max(pageStarts.length - 1, 0);
  const [pageStart, pageEnd] = pageRange(pageStarts, pageIndex);

  // Report the viewport so the bridge can resolve numbered and Enter commits.
  useEffect(() => {
    if (!hasTauri || !snapshot.selectable || !surfaceShown || !presentation || activePresentation !== presentation || pageCount === 0) return;
    const visibleIds = snapshot.candidates
      .slice(pageStart, pageEnd)
      .map((item) => item.id);
    const viewport = {
      page_starts: pageStarts.slice(0, -1),
      navigation_id: navigationId,
      page_index: pageIndex,
      page_count: pageCount,
      visible_ids: visibleIds,
      selected_id: selectedId,
    };
    const previous = lastViewport.current;
    if (previous
        && previous.navigation_id === viewport.navigation_id
        && previous.page_index === viewport.page_index
        && previous.page_count === viewport.page_count
        && previous.selected_id === viewport.selected_id
        && previous.page_starts.length === viewport.page_starts.length
        && previous.page_starts.every((start, index) => start === viewport.page_starts[index])
        && previous.visible_ids.length === viewport.visible_ids.length
        && previous.visible_ids.every((id, index) => id === viewport.visible_ids[index])) return;
    lastViewport.current = viewport;
    sendViewport(viewport);
    // `visibleIds` is derived from the listed values, so it is not listed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot, surfaceShown, activePresentation, presentation, pageIndex, pageCount, pageStart, pageEnd, selectedId, navigationId]);

  useEffect(
    () =>
      subscribeCandidateIntent((intent: CandidateIntent) => {
        const current = snapshotRef.current;
        if (!current.visible || !current.selectable) {
          return;
        }
        pendingIntents.current.push(intent);
        setIntentEpoch((epoch) => epoch + 1);
      }),
    [],
  );

  useLayoutEffect(() => {
    if (!snapshot.visible || !snapshot.selectable || pageStarts.length < 2) return;
    const intents = pendingIntents.current.splice(0);
    if (intents.length === 0) return;
    let next = navigation;
    let crossedPage = false;
    let movedOnPage = false;
    for (const intent of intents) {
      const before = next;
      next = applyCandidateIntent(next, pageStarts, snapshot.candidates, intent);
      if (next !== before) {
        if (next.pageIndex !== before.pageIndex) crossedPage = true;
        movedOnPage ||= "move" in intent.nav
          && next.pageIndex === before.pageIndex
          && next.selectedId !== before.selectedId;
      }
    }
    setAnimatedHighlightNavigationId(
      !crossedPage && movedOnPage ? next.navigationId : null,
    );
    setNavigation(next);
  }, [intentEpoch, snapshot, pageStarts, navigation]);

  const changePage = (delta: -1 | 1) => {
    if (!displayedSelectable || pageCount < 2) return;
    setAnimatedHighlightNavigationId(null);
    setNavigation((current) => {
      const nextPageIndex = Math.min(Math.max(current.pageIndex + delta, 0), pageCount - 1);
      if (nextPageIndex === current.pageIndex) return current;
      return {
        ...current,
        pageIndex: nextPageIndex,
        selectedId: snapshot.candidates[pageStarts[nextPageIndex]].id,
      };
    });
  };

  return (
    <>
      {showActivePresentation ? (
        <div
          style={candidateAppearanceStyle(appearance)}
          data-candidate-theme={appearance.theme}
          className={`candidate-frame${surfaceShown && entering ? " candidate-entering" : ""}${exiting ? " candidate-exiting" : ""}`}
          onAnimationEnd={(event) => {
            if (event.animationName === "candidate-frame-enter") {
              setEntering(false);
              sendCandidateTimingMark("enter_end", activePresentation?.snapshot.native_revision);
            }
            if (event.animationName === "candidate-frame-exit") finishExit();
          }}
        >
          <CandidateSurface
            presentation={activePresentation}
            selectable={displayedSelectable}
            onPageChange={changePage}
            animateHighlight={surfaceShown
              && !exiting
              && activePresentation === presentation
              && animatedHighlightNavigationId === activePresentation.navigation.navigationId}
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
