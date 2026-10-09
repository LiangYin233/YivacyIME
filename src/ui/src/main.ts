import "./style.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type ScreenRect = { left: number; top: number; right: number; bottom: number };
type CandidateItem = { id: number; ordinal: number; text: string; annotation?: string | null };
type CandidateSnapshot = {
  protocol_version: number;
  context_id: string;
  revision: number;
  visible: boolean;
  page_index: number;
  page_count: number;
  selected_candidate_id?: number | null;
  anchor: ScreenRect;
  candidates: CandidateItem[];
};

const root = document.querySelector<HTMLElement>("#candidate-root")!;
let current: CandidateSnapshot | null = null;

function send(action: unknown) {
  if ("__TAURI_INTERNALS__" in window) {
    void invoke("candidate_action", { action }).catch(() => undefined);
  } else {
    window.parent.postMessage({ channel: "yivacy-candidate", action }, "*");
  }
}

function uiDebug(message: string) {
  try {
    console.debug(`[yivacy-candidate] ${message}`);
  } catch {
    // Console access can be unavailable in a restricted WebView.
  }
}

function render(snapshot: CandidateSnapshot) {
  current = snapshot;
  uiDebug(`snapshot revision=${snapshot.revision} visible=${snapshot.visible} candidates=${snapshot.candidates.length}`);
  document.body.classList.toggle("preview", snapshot.context_id === "preview");
  document.body.classList.toggle("hidden", !snapshot.visible || snapshot.candidates.length === 0);
  root.replaceChildren();
  if (!snapshot.visible) return;

  const list = document.createElement("ol");
  list.className = "candidate-list";
  for (const item of snapshot.candidates) {
    const row = document.createElement("li");
    row.className = "candidate-row";
    row.classList.toggle("selected", item.id === snapshot.selected_candidate_id);
    row.dataset.candidateId = String(item.id);
    row.innerHTML = `<span class="ordinal">${item.ordinal}</span><span class="text"></span>${item.annotation ? `<span class="annotation"></span>` : ""}`;
    row.querySelector(".text")!.textContent = item.text;
    if (item.annotation) row.querySelector(".annotation")!.textContent = item.annotation;
    row.addEventListener("mousedown", (event) => {
      event.preventDefault();
      if (!current) return;
      send({ type: "select", context_id: current.context_id, revision: current.revision, candidate_id: item.id });
    });
    list.append(row);
  }
  root.append(list);
  const page = document.createElement("div");
  page.className = "page-indicator";
  page.textContent = `${snapshot.page_index + 1} / ${Math.max(snapshot.page_count, 1)}`;
  root.append(page);
}

window.addEventListener("message", (event) => {
  if (event.data?.channel !== "yivacy-candidate") return;
  if (event.data.type === "snapshot") render(event.data.snapshot as CandidateSnapshot);
});

if ("__TAURI_INTERNALS__" in window) {
  void listen<CandidateSnapshot>("candidate-snapshot", (event) => render(event.payload))
    .then(() => uiDebug("candidate-snapshot listener ready"))
    .catch((error) => uiDebug(`candidate-snapshot listener failed: ${String(error)}`));
  void invoke<CandidateSnapshot | null>("get_candidate_snapshot")
    .then((snapshot) => {
      uiDebug(`initial snapshot ${snapshot ? "loaded" : "empty"}`);
      if (snapshot) render(snapshot);
    })
    .catch((error) => uiDebug(`initial snapshot failed: ${String(error)}`));
} else {
  uiDebug("Tauri internals unavailable");
}

render({ protocol_version: 1, context_id: "preview", revision: 1, visible: false, page_index: 0, page_count: 0, anchor: { left: 0, top: 0, right: 0, bottom: 0 }, candidates: [] });
