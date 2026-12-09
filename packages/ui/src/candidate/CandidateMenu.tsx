import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { candidateAction, hasTauri } from "../ipc";
import { candidateAppearanceStyle, DEFAULT_CANDIDATE_UI } from "./appearance";
import { useCandidateAppearance, useSystemColorMode } from "./useCandidateAppearance";
import type { CandidateActionKind, CandidateMenuTarget } from "../types";

const MENU_EVENT = "candidate-menu-open";

const MENU_ITEMS: { action: CandidateActionKind; label: string }[] = [
  { action: "block", label: "屏蔽" },
  { action: "pin", label: "置顶" },
  { action: "boost", label: "提升排名" },
  { action: "lower", label: "降低排名" },
  { action: "delete_user_entry", label: "删除该用户词" },
];

/**
 * The standalone candidate menu window. The native side positions, shows and
 * hides it, so this page only renders the last opened target and forwards the
 * chosen action. It never takes focus: every press is a mouse press.
 */
export function CandidateMenu() {
  const [target, setTarget] = useState<CandidateMenuTarget | null>(null);
  const loadedAppearance = useCandidateAppearance();
  const appearanceStyle = candidateAppearanceStyle(
    loadedAppearance ?? DEFAULT_CANDIDATE_UI,
    useSystemColorMode(),
  );

  useEffect(() => {
    if (!hasTauri) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<CandidateMenuTarget>(MENU_EVENT, (event) => {
      if (!disposed) setTarget(event.payload);
    })
      .then((dispose) => {
        if (disposed) dispose();
        else unlisten = dispose;
      })
      .catch(() => {
        /* the window stays hidden without a target */
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  if (!target) return null;

  return (
    <div className="candidate-menu-frame" style={appearanceStyle}>
      <div className="candidate-menu" role="menu" aria-label={`候选操作：${target.text}`}>
        <div className="candidate-menu-title" title={target.text}>{target.text}</div>
        {MENU_ITEMS.map((item) => (
          <button
            key={item.action}
            type="button"
            role="menuitem"
            className="candidate-menu-item"
            disabled={!target.actionable}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => candidateAction(target.candidate_id, target.snapshot_revision, item.action)}
          >
            {item.label}
          </button>
        ))}
      </div>
    </div>
  );
}
