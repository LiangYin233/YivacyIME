import { usePopupPointer } from "./usePopupPointer";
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
  invokeCandidate,
  sendCandidateTimingMark,
  syncCandidateContentSize,
  watchCandidateTiming,
  subscribeCandidate,
  subscribeEvent,
} from "../ipc";
import {
  candidateListBudget,
  CandidateRowWidths,
  candidateRowKey,
  candidatePresentation,
  computePageStarts,
  computeVerticalPageStarts,
  extendPageStarts,
  measureRowWidths,
  pageRange,
  sameCandidateViewport,
  sameCandidateWindowGeometry,
  type CandidatePresentation,
  type CandidateWindowGeometry,
} from "./layout";
import { candidateReducer, initialCandidateState } from "./state";
import {
  CANDIDATE_METRICS,
  CANDIDATE_SURFACE_MIN_WIDTH_PX,
  CANDIDATE_VERTICAL_SURFACE_MIN_WIDTH_PX,
} from "../runtimeContracts";
import type {
  CandidateItem,
  CandidateTagConfig,
  CandidateViewport,
} from "../types";

/** How long the pointer rests on a candidate before its action menu opens. */
export const CANDIDATE_MENU_DWELL_MS = 500;

/** Shared markup keeps the measured page identical to the displayed page. */
function CandidateSurface({ presentation, candidateTags, selectable, menuEnabled, onPageChange, animateHighlight = false, measureOnly = false }: {
  presentation: CandidatePresentation;
  candidateTags: CandidateTagConfig;
  selectable: boolean;
  menuEnabled: boolean;
  onPageChange?: (delta: -1 | 1) => void;
  animateHighlight?: boolean;
  measureOnly?: boolean;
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
  if (hoveredId !== null && !page.some((item) => item.id === hoveredId)) {
    setHoveredId(null);
  }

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
      invokeCandidate("candidate_menu_open", {
        target: {
          candidate_id: item.id,
          text: item.text,
          snapshot_revision: revision,
          actionable: item.actionable,
          user_entry: item.tags?.includes("user") ?? false,
          pinned: item.pinned === true,
          anchor_x: bounds.left + bounds.width / 2,
          anchor_y: bounds.top + bounds.height / 2,
        },
      });
    }, CANDIDATE_MENU_DWELL_MS);
    return () => window.clearTimeout(timer);
  }, [hoveredId, selectable, menuEnabled, snapshot]);

  useLayoutEffect(() => {
    if (measureOnly) return;
    const list = listRef.current;
    const highlight = highlightRef.current;
    const selectedRow = navigation.selectedId === null
      ? null
      : list?.querySelector<HTMLElement>(`[data-candidate-id="${navigation.selectedId}"]`) ?? null;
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
  }, [presentation, navigation.selectedId, measureOnly]);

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
                    if (selectable && event.button === 0 && snapshot.snapshot_revision !== undefined) {
                      invokeCandidate("candidate_select", {
                        candidateId: item.id,
                        snapshotRevision: snapshot.snapshot_revision,
                      });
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
            <svg aria-hidden="true" focusable="false" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor"
              strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="14,7.5 9.5,12 14,16.5" />
            </svg>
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
            <svg aria-hidden="true" focusable="false" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor"
              strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="10,7.5 14.5,12 10,16.5" />
            </svg>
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
  usePopupPointer("candidate-pointer");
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
      subscribeEvent("candidate-append", (batch) => {
        lastViewport.current = null;
        dispatch({ type: "append", batch });
        sendCandidateTimingMark("snapshot", batch.native_revision);
      }),
      subscribeEvent("candidate-state", ({ state: stateUpdate, native_revision, limits, hide_generation }) => {
        dispatch({
          type: "state",
          stateUpdate,
          nativeRevision: native_revision,
          limits,
          hideGeneration: hide_generation,
        });
      }),
      subscribeEvent("candidate-intent", (intent) => {
        dispatch({ type: "intent", intent });
      }),
      subscribeEvent("candidate-display-changed", (limits) => {
        rowWidths.current.clear();
        layoutWidths.current = { candidates: null, widths: [] };
        dispatch({ type: "display_changed", limits });
      }),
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
      invokeCandidate("candidate_finish_exit", { generation: exitedGeneration });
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
      target: snapshot.target,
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
    invokeCandidate("candidate_viewport", { viewport });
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
          <CandidateSurface presentation={presentation} candidateTags={candidateTags} selectable={false} menuEnabled={false} measureOnly />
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
