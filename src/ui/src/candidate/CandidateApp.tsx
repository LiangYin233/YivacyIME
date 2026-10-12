import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  hasTauri,
  sendCandidate,
  sendViewport,
  subscribeCandidate,
  subscribeCandidateIntent,
  syncCandidateContentSize,
  uiDebug,
} from "../ipc";
import { computePageStarts, measureRowWidths, pageRange } from "./layout";
import type { CandidateIntent, CandidateSnapshot } from "../types";

// The window only renders content. Hiding and showing belong to the window
// layer, so this surface never toggles its own display state.
const PREVIEW_SNAPSHOT: CandidateSnapshot = {
  protocol_version: 2,
  context_id: "preview",
  revision: 1,
  visible: false,
  anchor: { left: 0, top: 0, right: 0, bottom: 0 },
  candidates: [],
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
  const [snapshot, setSnapshot] = useState<CandidateSnapshot>(PREVIEW_SNAPSHOT);
  const [pageLayout, setPageLayout] = useState<{ key: string; starts: number[] } | null>(null);
  const [pageIndex, setPageIndex] = useState(0);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const surfaceRef = useRef<HTMLElement>(null);
  const measureRef = useRef<HTMLDivElement>(null);
  const lockedHeightRef = useRef<number | null>(null);
  const snapshotLayoutKey = JSON.stringify([snapshot.context_id, snapshot.revision]);
  const pageStarts = pageLayout?.key === snapshotLayoutKey ? pageLayout.starts : [];

  // The latest view state for the intent listener, which is subscribed once.
  const stateRef = useRef({ snapshot, pageStarts, pageIndex, selectedId });
  stateRef.current = { snapshot, pageStarts, pageIndex, selectedId };

  useEffect(() => subscribeCandidate(setSnapshot), []);

  useEffect(() => {
    uiDebug(`snapshot revision=${snapshot.revision} visible=${snapshot.visible} candidates=${snapshot.candidates.length}`);
    const preview = snapshot.context_id === "preview";
    document.documentElement.className = preview ? "candidate-document preview-document" : "candidate-document";
    document.body.className = preview ? "candidate-body preview" : "candidate-body";
  }, [snapshot]);

  // Measure every row and break it into pages that never exceed the surface.
  useLayoutEffect(() => {
    if (!snapshot.visible) {
      setPageIndex(0);
      setSelectedId(null);
      return;
    }
    const starts = snapshot.candidates.length === 0
      ? []
      : computePageStarts(measureRowWidths(measureRef.current));
    setPageLayout({ key: snapshotLayoutKey, starts });
    setPageIndex(0);
    setSelectedId(null);
  }, [snapshot.context_id, snapshot.revision, snapshot.visible, snapshot.candidates, snapshotLayoutKey]);

  // Lock the first height only after the page layout for this snapshot has
  // committed, so the first measurement includes the rendered candidate row.
  useLayoutEffect(() => {
    if (!hasTauri || !snapshot.visible || pageLayout?.key !== snapshotLayoutKey) return;
    const surface = surfaceRef.current;
    if (!surface) return;
    const sync = () => {
      const width = Math.ceil(surface.scrollWidth + 2);
      lockedHeightRef.current ??= Math.ceil(surface.getBoundingClientRect().height);
      syncCandidateContentSize(width, lockedHeightRef.current);
    };
    const observer = new ResizeObserver(sync);
    observer.observe(surface);
    sync();
    return () => observer.disconnect();
  }, [snapshot.visible, snapshotLayoutKey, pageLayout]);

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
      context_id: snapshot.context_id,
      revision: snapshot.revision,
      page_index: pageIndex,
      page_count: pageCount,
      visible_ids: visibleIds,
      selected_id: selectedId,
    });
    // `visibleIds` is derived from the listed values, so it is not listed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot.context_id, snapshot.revision, snapshot.visible, pageIndex, pageCount, pageStart, pageEnd, selectedId]);

  useEffect(
    () =>
      subscribeCandidateIntent((intent: CandidateIntent) => {
        const current = stateRef.current;
        if (
          !current.snapshot.visible
          || intent.context_id !== current.snapshot.context_id
          || intent.revision !== current.snapshot.revision
        ) {
          return;
        }
        const starts = current.pageStarts;
        const count = Math.max(starts.length - 1, 0);
        if (count === 0) return;
        const index = Math.min(Math.max(current.pageIndex, 0), count - 1);
        const [start, end] = pageRange(starts, index);
        const length = end - start;
        if (length === 0) return;

        if ("page" in intent.nav) {
          setPageIndex(Math.min(Math.max(index + intent.nav.page.delta, 0), count - 1));
          setSelectedId(null);
          return;
        }

        const selected = current.selectedId;
        const position = selected === null
          ? 0
          : current.snapshot.candidates.findIndex((item) => item.id === selected) - start + 1;
        const target = (position > 0 ? position : 1) + intent.nav.move.delta;
        if (target < 1) {
          // Moving off the top turns to the previous page and lands on its last row.
          if (index > 0) {
            const [prevStart, prevEnd] = pageRange(starts, index - 1);
            setPageIndex(index - 1);
            setSelectedId(prevEnd > prevStart ? current.snapshot.candidates[prevEnd - 1].id : null);
          } else {
            setSelectedId(current.snapshot.candidates[start].id);
          }
          return;
        }
        if (target > length) {
          // Moving off the bottom turns to the next page and lands on its first row.
          if (index + 1 < count) {
            const [nextStart, nextEnd] = pageRange(starts, index + 1);
            setPageIndex(index + 1);
            setSelectedId(nextEnd > nextStart ? current.snapshot.candidates[nextStart].id : null);
          } else {
            setSelectedId(current.snapshot.candidates[end - 1].id);
          }
          return;
        }
        setSelectedId(current.snapshot.candidates[start + target - 1].id);
      }),
    [],
  );

  if (!snapshot.visible) return null;

  return (
    <>
      <section ref={surfaceRef} className="candidate-surface" aria-label="候选窗口">
        <div className="candidate-toolbar">
          <ol className="candidate-list">
            {page.map((item, index) => (
              <li
                key={item.id}
                className={item.id === selectedId ? "candidate-row selected" : "candidate-row"}
                onMouseDown={(event) => {
                  event.preventDefault();
                  sendCandidate({ type: "select", context_id: snapshot.context_id, revision: snapshot.revision, candidate_id: item.id });
                }}
              >
                <span className="ordinal">{index + 1}.</span>
                <span className="text">{item.text}</span>
                {item.annotation ? <span className="annotation">{item.annotation}</span> : null}
              </li>
            ))}
          </ol>
          <div className="page-indicator" aria-label="候选分页">{`${pageIndex + 1} / ${Math.max(pageCount, 1)}`}</div>
        </div>
      </section>
      {/* Off-screen measurement: identical rows give exact pixel widths. */}
      <div className="candidate-measure" aria-hidden="true" ref={measureRef}>
        {snapshot.candidates.map((item) => (
          <span className="candidate-row" key={item.id}>
            <span className="ordinal">{item.ordinal}.</span>
            <span className="text">{item.text}</span>
            {item.annotation ? <span className="annotation">{item.annotation}</span> : null}
          </span>
        ))}
      </div>
    </>
  );
}
