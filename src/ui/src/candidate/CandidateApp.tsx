import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  hasTauri,
  getCandidateWindowLimits,
  sendCandidate,
  sendViewport,
  subscribeCandidate,
  subscribeCandidateHide,
  subscribeCandidateIntent,
  syncCandidateContentSize,
} from "../ipc";
import {
  applyCandidateIntent,
  candidateListBudget,
  candidateKindLabel,
  candidateKindTitle,
  CANDIDATE_FRAME_PADDING_X,
  computePageStarts,
  DEFAULT_WINDOW_MAX_WIDTH,
  measureRowWidths,
  pageRange,
  sameCandidateWindowGeometry,
  updateCandidateWindowLimits,
  type CandidateNavigationState,
  type CandidateWindowGeometry,
} from "./layout";
import type { CandidateIntent, CandidateSnapshot, CandidateWindowLimits } from "../types";

// The window only renders content. Hiding and showing belong to the window
// layer, so this surface never toggles its own display state.
const INITIAL_SNAPSHOT: CandidateSnapshot = {
  visible: false,
  selectable: false,
  anchor: { left: 0, top: 0, right: 0, bottom: 0 },
  candidates: [],
};
const DEFAULT_WINDOW_LIMITS: CandidateWindowLimits = {
  maxWindowWidth: DEFAULT_WINDOW_MAX_WIDTH,
  maxWindowHeight: 360,
};
// A compact first layout keeps the initial page usable while native display
// metrics are loading or unavailable. Native geometry still clamps to the
// actual work area.
const FALLBACK_WINDOW_LIMITS: CandidateWindowLimits = {
  maxWindowWidth: 320,
  maxWindowHeight: 360,
};
const CANDIDATE_EXIT_FALLBACK_MS = 180;

/**
 * The candidate window owns pagination and the highlight.
 *
 * It measures every rendered row, breaks the list into pages that fit the
 * surface width, moves the highlight and turns pages on the navigation intents
 * the bridge forwards, and reports the viewport it shows so the bridge can
 * resolve numbered and Enter commits.
 */
export function CandidateApp() {
  const [snapshot, setSnapshot] = useState<CandidateSnapshot>(INITIAL_SNAPSHOT);
  const [exitingSnapshot, setExitingSnapshot] = useState<CandidateSnapshot | null>(null);
  const [entering, setEntering] = useState(false);
  const [windowLimits, setWindowLimits] = useState<CandidateWindowLimits>(
    hasTauri ? FALLBACK_WINDOW_LIMITS : DEFAULT_WINDOW_LIMITS,
  );
  const [pageLayout, setPageLayout] = useState<{ snapshot: CandidateSnapshot; starts: number[] } | null>(null);
  const [navigation, setNavigation] = useState<CandidateNavigationState>({ pageIndex: 0, selectedId: null, navigationId: 0 });
  const { pageIndex, selectedId, navigationId } = navigation;
  const pendingIntents = useRef<CandidateIntent[]>([]);
  const [intentEpoch, setIntentEpoch] = useState(0);
  const frameRef = useRef<HTMLDivElement>(null);
  const measureRef = useRef<HTMLDivElement>(null);
  const latestLimitsRequest = useRef(0);
  const visibilityTransition = useRef(0);
  const exitTimer = useRef<number | null>(null);
  const geometrySync = useRef<{
    version: number;
    pending: CandidateWindowGeometry | null;
    applied: CandidateWindowGeometry | null;
  }>({ version: 0, pending: null, applied: null });
  const surfaceMaxWidth = Math.max(1, windowLimits.maxWindowWidth - CANDIDATE_FRAME_PADDING_X);
  const surfaceMinWidth = Math.min(280, surfaceMaxWidth);
  const pageStarts = pageLayout?.snapshot === snapshot ? pageLayout.starts : [];
  const displayedSnapshot = snapshot.visible ? snapshot : exitingSnapshot;
  const displayedPageStarts = displayedSnapshot && pageLayout?.snapshot === displayedSnapshot
    ? pageLayout.starts
    : [];
  const [displayedPageStart, displayedPageEnd] = pageRange(
    displayedPageStarts,
    snapshot.visible ? pageIndex : 0,
  );
  const displayedPage = displayedSnapshot
    ? displayedSnapshot.candidates.slice(displayedPageStart, displayedPageEnd)
    : [];
  const displayedPageCount = Math.max(displayedPageStarts.length - 1, 0);

  // The latest view state for the intent listener, which is subscribed once.
  const stateRef = useRef({ snapshot, pageStarts, pageIndex, selectedId });
  stateRef.current = { snapshot, pageStarts, pageIndex, selectedId };

  useEffect(() => {
    const clearExitTimer = () => {
      if (exitTimer.current !== null) {
        window.clearTimeout(exitTimer.current);
        exitTimer.current = null;
      }
    };
    const applySnapshot = (next: CandidateSnapshot) => {
      const current = stateRef.current.snapshot;
      latestLimitsRequest.current += 1;
      if (!next.visible) {
        const currentGeometry = geometrySync.current;
        geometrySync.current = {
          version: currentGeometry.version + 1,
          pending: null,
          applied: null,
        };
        if (current.visible) {
          clearExitTimer();
          const transition = ++visibilityTransition.current;
          setExitingSnapshot(current);
          setEntering(false);
          exitTimer.current = window.setTimeout(() => {
            if (visibilityTransition.current !== transition || stateRef.current.snapshot.visible) return;
            setExitingSnapshot(null);
            exitTimer.current = null;
          }, CANDIDATE_EXIT_FALLBACK_MS);
        }
      } else {
        clearExitTimer();
        ++visibilityTransition.current;
        setExitingSnapshot(null);
        if (!current.visible) setEntering(true);
      }
      stateRef.current = { ...stateRef.current, snapshot: next };
      setSnapshot(next);
    };

    const unsubscribeSnapshot = subscribeCandidate(applySnapshot);
    const unsubscribeHide = subscribeCandidateHide(() => {
      const current = stateRef.current.snapshot;
      if (!current.visible) return;
      applySnapshot({ ...current, visible: false, selectable: false });
    });
    return () => {
      unsubscribeSnapshot();
      unsubscribeHide();
      if (exitTimer.current !== null) window.clearTimeout(exitTimer.current);
    };
  }, []);

  useEffect(() => {
    if (!snapshot.visible || !hasTauri) return;
    const request = latestLimitsRequest.current;
    void getCandidateWindowLimits(snapshot.anchor).then((limits) => {
      setWindowLimits((current) => updateCandidateWindowLimits(
        current,
        limits,
        request === latestLimitsRequest.current,
      ));
    });
  }, [snapshot]);

  // Measure every row and break pages to fit the anchor display's work area.
  useLayoutEffect(() => {
    if (!snapshot.visible) {
      setNavigation({ pageIndex: 0, selectedId: null, navigationId: 0 });
      return;
    }
    const starts = snapshot.candidates.length === 0
      ? []
      : computePageStarts(
        measureRowWidths(measureRef.current),
        candidateListBudget(windowLimits.maxWindowWidth),
      );
    setPageLayout({ snapshot, starts });
    setNavigation({ pageIndex: 0, selectedId: null, navigationId: 0 });
  }, [snapshot, windowLimits]);

  // Resize from the current page so both dimensions track changed content.
  useLayoutEffect(() => {
    if (!hasTauri || !snapshot.visible || pageLayout?.snapshot !== snapshot) return;
    const frame = frameRef.current;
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
      if (
        sameCandidateWindowGeometry(current.applied, geometry)
        || sameCandidateWindowGeometry(current.pending, geometry)
      ) return;

      const version = current.version + 1;
      geometrySync.current = { ...current, version, pending: geometry };
      void syncCandidateContentSize(geometry.width, geometry.height, geometry.anchor).then((applied) => {
        const latest = geometrySync.current;
        if (latest.version !== version) return;
        geometrySync.current = {
          version,
          pending: null,
          applied: applied ? geometry : latest.applied,
        };
      });
    };
    const observer = new ResizeObserver(sync);
    observer.observe(frame);
    sync();
    return () => observer.disconnect();
  }, [snapshot, pageLayout, windowLimits]);

  const pageCount = Math.max(pageStarts.length - 1, 0);
  const [pageStart, pageEnd] = pageRange(pageStarts, pageIndex);

  // Report the viewport so the bridge can resolve numbered and Enter commits.
  useEffect(() => {
    if (!hasTauri || !snapshot.visible || pageCount === 0) return;
    const visibleIds = snapshot.candidates
      .slice(pageStart, pageEnd)
      .map((item) => item.id);
    sendViewport({
      navigation_id: navigationId,
      page_index: pageIndex,
      page_count: pageCount,
      visible_ids: visibleIds,
      selected_id: selectedId,
    });
    // `visibleIds` is derived from the listed values, so it is not listed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot, pageIndex, pageCount, pageStart, pageEnd, selectedId, navigationId]);

  useEffect(
    () =>
      subscribeCandidateIntent((intent: CandidateIntent) => {
        const current = stateRef.current;
        if (!current.snapshot.visible) {
          return;
        }
        pendingIntents.current.push(intent);
        setIntentEpoch((epoch) => epoch + 1);
      }),
    [],
  );

  useLayoutEffect(() => {
    if (!snapshot.visible || pageStarts.length < 2) return;
    const intents = pendingIntents.current.splice(0);
    if (intents.length === 0) return;
    setNavigation((current) => intents.reduce(
      (next, intent) => applyCandidateIntent(next, pageStarts, snapshot.candidates, intent), current,
    ));
  }, [intentEpoch, snapshot, pageStarts]);

  if (!displayedSnapshot) return null;

  return (
    <>
      <div
        ref={frameRef}
        className={`candidate-frame${snapshot.visible && entering ? " candidate-entering" : ""}${snapshot.visible ? "" : " candidate-exiting"}`}
        onAnimationEnd={(event) => {
          if (event.animationName === "candidate-frame-enter") setEntering(false);
          if (event.animationName === "candidate-frame-exit" && !snapshot.visible) {
            if (exitTimer.current !== null) window.clearTimeout(exitTimer.current);
            exitTimer.current = null;
            ++visibilityTransition.current;
            setExitingSnapshot(null);
          }
        }}
      >
        <section
          className="candidate-surface"
          aria-label="候选窗口"
          style={{ minWidth: surfaceMinWidth, maxWidth: surfaceMaxWidth }}
        >
          <div className="candidate-toolbar">
            <ol className="candidate-list">
              {displayedPage.map((item, index) => (
                <li
                  key={item.id}
                  className={`candidate-row${item.id === selectedId ? " selected" : ""}${displayedSnapshot.selectable ? "" : " disabled"}`}
                  aria-disabled={!displayedSnapshot.selectable}
                  onMouseDown={(event) => {
                    event.preventDefault();
                    if (!snapshot.visible || !displayedSnapshot.selectable) return;
                    sendCandidate({ type: "select", candidate_id: item.id });
                  }}
                >
                  <span className="ordinal">{index + 1}.</span>
                  <span
                    className={`candidate-kind kind-${item.kind}`}
                    title={candidateKindTitle(item.kind)}
                  >
                    {candidateKindLabel(item.kind)}
                  </span>
                  <span className="text">{item.text}</span>
                  {item.annotation ? <span className="annotation">{item.annotation}</span> : null}
                </li>
              ))}
            </ol>
            <div className="page-indicator" aria-label="候选分页">{`${(snapshot.visible ? pageIndex : 0) + 1} / ${Math.max(displayedPageCount, 1)}`}</div>
          </div>
        </section>
      </div>
      {/* Off-screen measurement: identical rows give exact pixel widths. */}
      <div className="candidate-measure" aria-hidden="true" ref={measureRef}>
        {snapshot.candidates.map((item) => (
          <span className="candidate-row" key={item.id}>
            <span className="ordinal">{item.ordinal}.</span>
            <span className={`candidate-kind kind-${item.kind}`}>{candidateKindLabel(item.kind)}</span>
            <span className="text">{item.text}</span>
            {item.annotation ? <span className="annotation">{item.annotation}</span> : null}
          </span>
        ))}
      </div>
    </>
  );
}
