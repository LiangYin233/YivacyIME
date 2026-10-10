import { useEffect, useState } from "react";
import { sendCandidate, subscribeCandidate, uiDebug } from "../ipc";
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

  useEffect(() => subscribeCandidate(setSnapshot), []);

  useEffect(() => {
    uiDebug(`snapshot revision=${snapshot.revision} visible=${snapshot.visible} candidates=${snapshot.candidates.length}`);
    document.body.className = snapshot.context_id === "preview" ? "candidate-body preview" : "candidate-body";
  }, [snapshot]);

  if (snapshot.candidates.length === 0) return null;

  return (
    <>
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
            <span className="ordinal">{item.ordinal}</span>
            <span className="text">{item.text}</span>
            {item.annotation ? <span className="annotation">{item.annotation}</span> : null}
          </li>
        ))}
      </ol>
      <div className="page-indicator">{`${snapshot.page_index + 1} / ${Math.max(snapshot.page_count, 1)}`}</div>
    </>
  );
}
