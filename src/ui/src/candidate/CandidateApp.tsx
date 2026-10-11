import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { hasTauri, sendCandidate, subscribeCandidate, syncCandidateContentSize, uiDebug } from "../ipc";
import type { CandidateSnapshot } from "../types";

// The window only renders content. Hiding and showing belong to the window
// layer, so this surface never toggles its own display state.
const PREVIEW_SNAPSHOT: CandidateSnapshot = {
  protocol_version: 1,
  context_id: "preview",
  revision: 1,
  visible: false,
  page_index: 0,
  page_count: 0,
  anchor: { left: 0, top: 0, right: 0, bottom: 0 },
  candidates: [],
};

export function CandidateApp() {
  const [snapshot, setSnapshot] = useState<CandidateSnapshot>(PREVIEW_SNAPSHOT);
  const surfaceRef = useRef<HTMLElement>(null);
  const lockedHeightRef = useRef<number | null>(null);

  useEffect(() => subscribeCandidate(setSnapshot), []);

  useEffect(() => {
    uiDebug(`snapshot revision=${snapshot.revision} visible=${snapshot.visible} candidates=${snapshot.candidates.length}`);
    const preview = snapshot.context_id === "preview";
    document.documentElement.className = preview ? "candidate-document preview-document" : "candidate-document";
    document.body.className = preview ? "candidate-body preview" : "candidate-body";
  }, [snapshot]);

  useLayoutEffect(() => {
    if (!hasTauri || !snapshot.visible) return;
    const surface = surfaceRef.current;
    if (!surface) return;
    const sync = () => {
      const width = Math.ceil(surface.scrollWidth + 2);
      lockedHeightRef.current ??= Math.ceil(surface.scrollHeight + 2);
      syncCandidateContentSize(width, lockedHeightRef.current);
    };
    const observer = new ResizeObserver(sync);
    observer.observe(surface);
    sync();
    return () => observer.disconnect();
  }, [snapshot.visible, snapshot.revision]);

  if (!snapshot.visible) return null;

  return (
    <section ref={surfaceRef} className="candidate-surface" aria-label="候选窗口">
      <div className="candidate-toolbar">
        <ol className="candidate-list">
          {snapshot.candidates.map((item) => (
            <li
              key={item.id}
              className={item.id === snapshot.selected_candidate_id ? "candidate-row selected" : "candidate-row"}
              onMouseDown={(event) => {
                event.preventDefault();
                sendCandidate({ type: "select", context_id: snapshot.context_id, revision: snapshot.revision, candidate_id: item.id });
              }}
            >
              <span className="ordinal">{item.ordinal}.</span>
              <span className="text">{item.text}</span>
              {item.annotation ? <span className="annotation">{item.annotation}</span> : null}
            </li>
          ))}
        </ol>
        <div className="page-indicator" aria-label="候选分页">{`${snapshot.page_index + 1} / ${Math.max(snapshot.page_count, 1)}`}</div>
      </div>
    </section>
  );
}
