import { listen } from "@tauri-apps/api/event";
import { DEFAULT_CANDIDATE_UI, candidateAppearanceStyle } from "./appearance";
import { invokeSettings } from "../ipc";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  hasTauri,
  finishCandidateExit,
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
  candidatePresentation,
  CANDIDATE_FRAME_PADDING_X,
  computePageStarts,
  initialCandidateNavigation,
  DEFAULT_WINDOW_MAX_WIDTH,
  measureRowWidths,
  pageRange,
  sameCandidateWindowGeometry,
  updateCandidateWindowLimits,
  type CandidateNavigationState,
  type CandidatePageLayout,
  type CandidatePresentation,
  type CandidateWindowGeometry,
} from "./layout";
import type { CandidateUiConfig, CandidateIntent, CandidateSnapshot, CandidateWindowLimits } from "../types";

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


/**
 * The candidate window owns pagination and the highlight.
 *
 * It measures every rendered row, breaks the list into pages that fit the
 * surface width, moves the highlight and turns pages on the navigation intents
 * the bridge forwards, and reports the viewport it shows so the bridge can
 * resolve numbered and Enter commits.
 */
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
  const [snapshot, setSnapshot] = useState<CandidateSnapshot>(INITIAL_SNAPSHOT);
  const [exitingPresentation, setExitingPresentation] = useState<CandidatePresentation | null>(null);
  const [surfaceShown, setSurfaceShown] = useState(false);
  const [entering, setEntering] = useState(false);
  const [windowLimits, setWindowLimits] = useState<CandidateWindowLimits>(
    hasTauri ? FALLBACK_WINDOW_LIMITS : DEFAULT_WINDOW_LIMITS,
  );
  const [limitsSnapshot, setLimitsSnapshot] = useState<CandidateSnapshot | null>(null);
  const [pageLayout, setPageLayout] = useState<CandidatePageLayout | null>(null);
  const [navigation, setNavigation] = useState<CandidateNavigationState>({ pageIndex: 0, selectedId: null, navigationId: 0 });
  const { pageIndex, selectedId, navigationId } = navigation;
  const pendingIntents = useRef<CandidateIntent[]>([]);
  const [intentEpoch, setIntentEpoch] = useState(0);
  const frameRef = useRef<HTMLDivElement>(null);
  const measureRef = useRef<HTMLDivElement>(null);
  const latestLimitsRequest = useRef(0);
  const visibilityTransition = useRef(0);
  const exitTimer = useRef<number | null>(null);
  const shownRef = useRef(false);
  const hideGeneration = useRef<number | null>(null);
  const lastPresented = useRef<CandidatePresentation | null>(null);
  const geometrySync = useRef<{
    version: number;
    pending: CandidateWindowGeometry | null;
    applied: CandidateWindowGeometry | null;
  }>({ version: 0, pending: null, applied: null });
  const limitsReady = !hasTauri || limitsSnapshot === snapshot;
  const pageStarts = pageLayout?.snapshot === snapshot ? pageLayout.starts : [];
  const presentation = useMemo(
    () => limitsReady ? candidatePresentation(snapshot, pageLayout, windowLimits, navigation) : null,
    [snapshot, pageLayout, windowLimits, navigation, limitsReady],
  );
  const displayed = presentation ?? (surfaceShown ? lastPresented.current : exitingPresentation);
  const preparing = presentation !== null && !surfaceShown;
  const exiting = presentation === null && !surfaceShown && displayed !== null;
  const displayedSnapshot = displayed?.snapshot;
  const displayedPageStarts = displayed?.starts ?? [];
  const displayedNavigation = displayed?.navigation;
  const [displayedPageStart, displayedPageEnd] = pageRange(
    displayedPageStarts,
    displayedNavigation?.pageIndex ?? 0,
  );
  const displayedPage = displayedSnapshot
    ? displayedSnapshot.candidates.slice(displayedPageStart, displayedPageEnd)
    : [];
  const displayedPageCount = Math.max(displayedPageStarts.length - 1, 0);
  const displayedSelectable = surfaceShown && displayedSnapshot === snapshot && snapshot.selectable;
  const displayedDisabled = exiting ? !displayedSnapshot?.selectable : !displayedSelectable;
  const surfaceMaxWidth = Math.max(1, (displayed?.limits ?? windowLimits).maxWindowWidth - CANDIDATE_FRAME_PADDING_X);
  const surfaceMinWidth = Math.min(280, surfaceMaxWidth);

  // The latest view state for the intent listener, which is subscribed once.
  const stateRef = useRef({ snapshot, pageStarts, pageIndex, selectedId });
  stateRef.current = { snapshot, pageStarts, pageIndex, selectedId };

  useLayoutEffect(() => {
    if (surfaceShown && presentation) lastPresented.current = presentation;
  }, [surfaceShown, presentation]);

  useEffect(() => {
    const clearExitTimer = () => {
      if (exitTimer.current !== null) {
        window.clearTimeout(exitTimer.current);
        exitTimer.current = null;
      }
    };
    const applySnapshot = (next: CandidateSnapshot) => {
      latestLimitsRequest.current += 1;
      pendingIntents.current = [];
      const currentGeometry = geometrySync.current;
      const hasContent = next.visible && next.candidates.length > 0;
      geometrySync.current = {
        version: currentGeometry.version + 1,
        pending: null,
        applied: hasContent ? currentGeometry.applied : null,
      };
      if (!hasContent) {
        if (shownRef.current && lastPresented.current) {
          clearExitTimer();
          const transition = ++visibilityTransition.current;
          setExitingPresentation(lastPresented.current);
          exitTimer.current = window.setTimeout(() => {
            if (visibilityTransition.current !== transition || shownRef.current) return;
            setExitingPresentation(null);
            if (hideGeneration.current !== null) finishCandidateExit(hideGeneration.current);
            hideGeneration.current = null;
            exitTimer.current = null;
          }, appearanceRef.current.exit_ms + 60);
        }
        shownRef.current = false;
        setSurfaceShown(false);
        setEntering(false);
      }
      stateRef.current = { ...stateRef.current, snapshot: next };
      setSnapshot(next);
    };

    const unsubscribeSnapshot = subscribeCandidate(applySnapshot);
    const unsubscribeHide = subscribeCandidateHide((generation) => {
      hideGeneration.current = generation;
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
      if (request !== latestLimitsRequest.current) return;
      setWindowLimits((current) => updateCandidateWindowLimits(
        current,
        limits,
        request === latestLimitsRequest.current,
      ));
      setLimitsSnapshot(snapshot);
    });
  }, [snapshot]);

  // Measure every row and break pages to fit the anchor display's work area.
  useLayoutEffect(() => {
    if (!snapshot.visible || snapshot.candidates.length === 0) {
      setNavigation({ pageIndex: 0, selectedId: null, navigationId: 0 });
      return;
    }
    if (!limitsReady) return;
    const starts = computePageStarts(
      measureRowWidths(measureRef.current),
      candidateListBudget(windowLimits.maxWindowWidth),
    );
    setPageLayout({ snapshot, limits: windowLimits, starts });
    setNavigation(initialCandidateNavigation(snapshot, starts));
  }, [snapshot, windowLimits, limitsReady]);

  // Resize from the current page so both dimensions track changed content.
  useLayoutEffect(() => {
    if (!presentation) return;
    const frame = frameRef.current;
    if (!frame) return;
    const sync = () => {
      const bounds = frame.getBoundingClientRect();
      const geometry: CandidateWindowGeometry = {
        snapshot,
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
      const result = hasTauri
        ? syncCandidateContentSize(geometry.width, geometry.height, snapshot)
        : Promise.resolve(true);
      void result.then((applied) => {
        const latest = geometrySync.current;
        if (latest.version !== version || stateRef.current.snapshot !== snapshot) return;
        geometrySync.current = {
          version,
          pending: null,
          applied: applied ? geometry : latest.applied,
        };
        if (applied && !shownRef.current) {
          if (exitTimer.current !== null) window.clearTimeout(exitTimer.current);
          exitTimer.current = null;
          ++visibilityTransition.current;
          shownRef.current = true;
          hideGeneration.current = null;
          setExitingPresentation(null);
          setSurfaceShown(true);
          setEntering(true);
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
    if (!hasTauri || !surfaceShown || !presentation || pageCount === 0) return;
    const visibleIds = snapshot.candidates
      .slice(pageStart, pageEnd)
      .map((item) => item.id);
    sendViewport({
      page_starts: pageStarts.slice(0, -1),
      navigation_id: navigationId,
      page_index: pageIndex,
      page_count: pageCount,
      visible_ids: visibleIds,
      selected_id: selectedId,
    });
    // `visibleIds` is derived from the listed values, so it is not listed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot, surfaceShown, presentation, pageIndex, pageCount, pageStart, pageEnd, selectedId, navigationId]);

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

  return (
    <>
      {displayedSnapshot ? (
        <div
          ref={frameRef}
          style={candidateAppearanceStyle(appearance)}
          data-candidate-theme={appearance.theme}
          className={`candidate-frame${preparing ? " candidate-preparing" : ""}${surfaceShown && entering ? " candidate-entering" : ""}${exiting ? " candidate-exiting" : ""}`}
          onAnimationEnd={(event) => {
            if (event.animationName === "candidate-frame-enter") setEntering(false);
            if (event.animationName === "candidate-frame-exit" && !shownRef.current) {
              if (exitTimer.current !== null) window.clearTimeout(exitTimer.current);
              exitTimer.current = null;
              ++visibilityTransition.current;
              setExitingPresentation(null);
              if (hideGeneration.current !== null) finishCandidateExit(hideGeneration.current);
              hideGeneration.current = null;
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
                    className={`candidate-row${item.id === displayedNavigation?.selectedId ? " selected" : ""}${displayedDisabled ? " disabled" : ""}`}
                    aria-disabled={!displayedSelectable}
                    onMouseDown={(event) => {
                      event.preventDefault();
                      if (!displayedSelectable) return;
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
              <div className="page-indicator" aria-label="候选分页">{`${(displayedNavigation?.pageIndex ?? 0) + 1} / ${displayedPageCount}`}</div>
            </div>
          </section>
        </div>
      ) : null}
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
