import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  hasTauri,
  getCandidateWindowLimits,
  sendCandidate,
  sendViewport,
  subscribeCandidate,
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
  type CandidateNavigationState,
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
  const [windowLimitsState, setWindowLimitsState] = useState<{
    snapshot: CandidateSnapshot;
    limits: CandidateWindowLimits;
  } | null>(null);
  const [pageLayout, setPageLayout] = useState<{ snapshot: CandidateSnapshot; starts: number[] } | null>(null);
  const [navigation, setNavigation] = useState<CandidateNavigationState>({ pageIndex: 0, selectedId: null, navigationId: 0 });
  const { pageIndex, selectedId, navigationId } = navigation;
  const pendingIntents = useRef<CandidateIntent[]>([]);
  const [intentEpoch, setIntentEpoch] = useState(0);
  const frameRef = useRef<HTMLDivElement>(null);
  const measureRef = useRef<HTMLDivElement>(null);
  const windowLimits = windowLimitsState?.snapshot === snapshot
    ? windowLimitsState.limits
    : DEFAULT_WINDOW_LIMITS;
  const surfaceMaxWidth = Math.max(1, windowLimits.maxWindowWidth - CANDIDATE_FRAME_PADDING_X);
  const surfaceMinWidth = Math.min(280, surfaceMaxWidth);
  const pageStarts = pageLayout?.snapshot === snapshot ? pageLayout.starts : [];

  // The latest view state for the intent listener, which is subscribed once.
  const stateRef = useRef({ snapshot, pageStarts, pageIndex, selectedId });
  stateRef.current = { snapshot, pageStarts, pageIndex, selectedId };

  useEffect(() => subscribeCandidate((next) => {
    stateRef.current = { ...stateRef.current, snapshot: next };
    setSnapshot(next);
  }), []);

  useEffect(() => {
    if (!snapshot.visible) {
      setWindowLimitsState(null);
      return;
    }
    let active = true;
    if (hasTauri) {
      void getCandidateWindowLimits(snapshot.anchor).then((limits) => {
        if (active && limits) setWindowLimitsState({ snapshot, limits });
      });
    } else {
      setWindowLimitsState({ snapshot, limits: DEFAULT_WINDOW_LIMITS });
    }
    return () => {
      active = false;
    };
  }, [snapshot]);

  // Measure every row and break pages to fit the anchor display's work area.
  useLayoutEffect(() => {
    if (!snapshot.visible) {
      setNavigation({ pageIndex: 0, selectedId: null, navigationId: 0 });
      return;
    }
    if (hasTauri && windowLimitsState?.snapshot !== snapshot) return;
    const starts = snapshot.candidates.length === 0
      ? []
      : computePageStarts(
        measureRowWidths(measureRef.current),
        candidateListBudget(windowLimits.maxWindowWidth),
      );
    setPageLayout({ snapshot, starts });
    setNavigation({ pageIndex: 0, selectedId: null, navigationId: 0 });
  }, [snapshot, windowLimits, windowLimitsState]);

  // Resize from the current page so both dimensions track changed content.
  useLayoutEffect(() => {
    if (!hasTauri || !snapshot.visible || windowLimitsState?.snapshot !== snapshot
      || pageLayout?.snapshot !== snapshot) return;
    const frame = frameRef.current;
    if (!frame) return;
    const sync = () => {
      const bounds = frame.getBoundingClientRect();
      const width = Math.ceil(bounds.width);
      syncCandidateContentSize(width, Math.ceil(bounds.height), snapshot.anchor);
    };
    const observer = new ResizeObserver(sync);
    observer.observe(frame);
    sync();
    return () => observer.disconnect();
  }, [snapshot, pageLayout, windowLimitsState]);

  const pageCount = Math.max(pageStarts.length - 1, 0);
  const [pageStart, pageEnd] = pageRange(pageStarts, pageIndex);
  const page = snapshot.candidates.slice(pageStart, pageEnd);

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

  if (!snapshot.visible) return null;

  return (
    <>
      <div ref={frameRef} className="candidate-frame">
        <section
          className="candidate-surface"
          aria-label="候选窗口"
          style={{ minWidth: surfaceMinWidth, maxWidth: surfaceMaxWidth }}
        >
          <div className="candidate-toolbar">
            <ol className="candidate-list">
              {page.map((item, index) => (
                <li
                  key={item.id}
                  className={`candidate-row${item.id === selectedId ? " selected" : ""}${snapshot.selectable ? "" : " disabled"}`}
                  aria-disabled={!snapshot.selectable}
                  onMouseDown={(event) => {
                    event.preventDefault();
                    if (!snapshot.selectable) return;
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
            <div className="page-indicator" aria-label="候选分页">{`${pageIndex + 1} / ${Math.max(pageCount, 1)}`}</div>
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
