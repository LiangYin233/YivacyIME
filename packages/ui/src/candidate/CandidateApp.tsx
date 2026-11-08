import ChevronLeftRoundedIcon from "@mui/icons-material/ChevronLeftRounded";
import ChevronRightRoundedIcon from "@mui/icons-material/ChevronRightRounded";
import { candidateAppearanceStyle } from "./appearance";
import { useCandidateAppearance, useCandidateSurface } from "./surface";
import { CandidateUpdates } from "./updates";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  hasTauri,
  getCandidateWindowLimits,
  selectCandidate,
  sendCandidateTimingMark,
  sendViewport,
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
  CANDIDATE_METRICS,
  computePageStarts,
  DEFAULT_WINDOW_MAX_WIDTH,
  extendPageStarts,
  measureRowWidths,
  MIN_SURFACE_WIDTH,
  pageRange,
  sameCandidateAnchor,
  updateCandidateWindowLimits,
  type CandidateNavigationState,
  type CandidatePageLayout,
  type CandidatePresentation,
} from "./layout";
import type { CandidateItem, CandidateIntent, CandidateSnapshot, CandidateStateUpdate, CandidateViewport, CandidateWindowLimits } from "../types";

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
    <section className="candidate-surface" aria-label="候选窗口" style={{ minWidth: Math.min(MIN_SURFACE_WIDTH, maxWidth), maxWidth }}>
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
  const [snapshot, setSnapshot] = useState<CandidateSnapshot>(INITIAL_SNAPSHOT);
  const [windowLimits, setWindowLimits] = useState<CandidateWindowLimits>(
    hasTauri ? FALLBACK_WINDOW_LIMITS : DEFAULT_WINDOW_LIMITS,
  );
  const [limitsAnchor, setLimitsAnchor] = useState<CandidateSnapshot["anchor"] | null>(null);
  const [pageLayout, setPageLayout] = useState<CandidatePageLayout | null>(null);
  const [navigation, setNavigation] = useState<CandidateNavigationState>({ pageIndex: 0, selectedId: null, navigationId: 0 });
  const lastViewport = useRef<CandidateViewport | null>(null);
  const [animatedHighlightNavigationId, setAnimatedHighlightNavigationId] = useState<number | null>(null);
  const { pageIndex, selectedId, navigationId } = navigation;
  const pendingIntents = useRef<CandidateIntent[]>([]);
  const [intentEpoch, setIntentEpoch] = useState(0);
  const measureRef = useRef<HTMLDivElement>(null);
  const [rowWidths] = useState(() => new CandidateRowWidths());
  const [measurementEpoch, setMeasurementEpoch] = useState(0);
  const measurementRows = useMemo(() => {
    const unique = new Map(snapshot.candidates.map((item) => [candidateRowKey(item), item]));
    return [...unique].filter(([key]) => !rowWidths.has(key));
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
  const preservedNavigationSnapshot = useRef<CandidateSnapshot | null>(null);
  const appendFlush = useRef<number | null>(null);
  const limitsReady = !hasTauri || (limitsAnchor !== null && sameCandidateAnchor(limitsAnchor, snapshot.anchor)) || candidateLimitsContainAnchor(windowLimits, snapshot.anchor);
  const pageStarts = pageLayout?.candidates === snapshot.candidates ? pageLayout.starts : [];
  const presentation = useMemo(
    () => limitsReady ? candidatePresentation(snapshot, pageLayout, windowLimits, navigation) : null,
    [snapshot, pageLayout, windowLimits, navigation, limitsReady],
  );
  const surface = useCandidateSurface(snapshot, presentation, windowLimits, appearance);
  const { activePresentation, surfaceShown, entering, exiting, stageRef } = surface;
  const displayedSelectable = surfaceShown && !exiting && activePresentation === presentation && snapshot.selectable;
  const showActivePresentation = activePresentation !== null && (snapshot.visible || exiting);

  const [updates] = useState(() => new CandidateUpdates(INITIAL_SNAPSHOT));

  useEffect(() => {
    const applySnapshot = (incoming: CandidateSnapshot) => {
      const next = updates.replace(incoming);
      if (!next) return;
      latestLimitsRequest.current += 1;
      pendingIntents.current = [];
      setAnimatedHighlightNavigationId(null);
      setNavigation((current) => ({ ...current, navigationId: 0 }));
      lastViewport.current = null;
      // The replaced list ends any append chain and every report in flight.
      appendedFrom.current = null;
      const hasContent = surface.updateVisibility(next);
      if (hasContent && next.candidates.length > 0 && !next.selectable && surface.isShown()) {
        preservedNavigationSnapshot.current = next;
      }
      setSnapshot(next);
      sendCandidateTimingMark("snapshot", next.native_revision);
    };

    const applyState = (state: CandidateStateUpdate, nativeRevision: number) => {
      const current = updates.snapshot;
      const next = updates.updateState(state, nativeRevision);
      if (!next) return;
      const anchorChanged = !sameCandidateAnchor(current.anchor, state.anchor);
      if (anchorChanged) latestLimitsRequest.current += 1;
      if (preservedNavigationSnapshot.current?.candidates === current.candidates) {
        preservedNavigationSnapshot.current = next;
      }
      if (surface.updateVisibility(next)) surface.clearHideRequest();
      setSnapshot(next);
    };

    /** Renders the rows merged by consecutive tail batches in one pass. */
    const flushAppends = () => {
      appendFlush.current = null;
      setSnapshot(updates.snapshot);
    };

    const unsubscribeSnapshot = subscribeCandidate(applySnapshot);
    const unsubscribeAppend = subscribeCandidateAppend(({candidates, native_revision}) => {
      const current = updates.snapshot;
      const next = updates.append(candidates, native_revision);
      if (!next) return;
      lastViewport.current = null;
      // The appended rows extend the list the current pages were measured from,
      // so pagination can reuse those breaks instead of re-measuring the list.
      if (layoutWidths.current.candidates === current.candidates) {
        appendedFrom.current = current.candidates;
      }
      preservedNavigationSnapshot.current = next;
      sendCandidateTimingMark("snapshot", native_revision);
      if (appendFlush.current === null) appendFlush.current = window.setTimeout(flushAppends, 0);
    });
    const unsubscribeState = subscribeCandidateState(({state, native_revision}) => {
      applyState(state, native_revision);
    });
    const unsubscribeAnchor = subscribeCandidateAnchor((anchor, revision) => {
      const next = updates.updateAnchor(anchor, revision);
      if (!next) return;
      latestLimitsRequest.current += 1;
      setAnimatedHighlightNavigationId(null);
      preservedNavigationSnapshot.current = next;
      surface.invalidateGeometry(true);
      setSnapshot(next);
    });
    const unsubscribeHide = subscribeCandidateHide((generation, nativeRevision) => {
      const current = updates.snapshot;
      if (current.native_revision !== undefined && nativeRevision < current.native_revision) return;
      surface.requestHide(generation);
      if (!current.visible) return;
      applyState({ ...current, visible: false, selectable: false }, nativeRevision);
    });
    return () => {
      unsubscribeSnapshot();
      unsubscribeAppend();
      unsubscribeState();
      unsubscribeAnchor();
      unsubscribeHide();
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
      rowWidths.clear();
      layoutWidths.current = { candidates: null, widths: [] };
      setMeasurementEpoch((epoch) => epoch + 1);
      setWindowLimits((current) => ({ ...current, displayBounds: undefined }));
      setLimitsAnchor(null);
      surface.invalidateGeometry(false);
      const current = updates.snapshot;
      if (current.visible) {
        const next = { ...current };
        updates.snapshot = next;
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
      return fresh.get(key) ?? rowWidths.get(key) ?? 0;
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
    for (const [key, width] of fresh) rowWidths.set(key, width);
    if (fresh.size > 0) setMeasurementEpoch((epoch) => epoch + 1);

    const budget = candidateListBudget(windowLimits.maxWindowWidth);
    const starts = extendsPrevious && pageLayout && pageLayout.limits === windowLimits
      ? extendPageStarts(pageLayout.starts, widths, budget, candidatesPerPage)
      : computePageStarts(widths, budget, candidatesPerPage);
    setPageLayout({ candidates, limits: windowLimits, candidatesPerPage, starts });
    const nextNavigation = candidateNavigationForLayout(snapshot, starts, navigation, preserveNavigation);
    setNavigation(nextNavigation);
  }, [snapshot.candidates, snapshot.visible, snapshot.selected_id, windowLimits, limitsReady, appearance.candidates_per_page]);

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
      visible_ids: visibleIds,
      selected_id: selectedId,
    };
    const previous = lastViewport.current;
    if (previous
        && previous.navigation_id === viewport.navigation_id
        && previous.page_index === viewport.page_index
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
        const current = updates.snapshot;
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
              surface.finishEnter();
            }
            if (event.animationName === "candidate-frame-exit") surface.finishExit();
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
