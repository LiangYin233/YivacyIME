import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { candidateAction, hasTauri, reportCandidateMenuReady, reportCandidateMenuSize } from "../ipc";
import { candidateAppearanceStyle, DEFAULT_CANDIDATE_UI } from "./appearance";
import { useCandidateAppearance, useSystemColorMode } from "./useCandidateAppearance";
import type { CandidateActionKind, CandidateMenuTarget } from "../types";

const MENU_EVENT = "candidate-menu-open";

/** Transparent padding of `.candidate-menu-frame` on both sides, in pixels. */
const FRAME_PADDING_PX = 16;

type MenuItem = { action: CandidateActionKind; label: string; pinned?: boolean };

const BLOCK_ITEM: MenuItem = { action: "block", label: "屏蔽" };
const PIN_ITEM: MenuItem = { action: "pin", label: "置顶" };
const DELETE_ITEM: MenuItem = { action: "delete_user_entry", label: "删除该用户词" };

/**
 * The quick count buttons follow the candidate: a user dictionary word counts
 * in its permanent row, any other candidate counts in the dynamic frequency row.
 * The pin item carries the pinned state, so the menu marks it and a second
 * press cancels the pin.
 */
function menuItems(target: CandidateMenuTarget): MenuItem[] {
  const count = target.user_entry ? "用户词典次数" : "动态调频";
  const items = [
    BLOCK_ITEM,
    { ...PIN_ITEM, pinned: target.pinned },
    { action: { adjust_count: { delta: 1 } }, label: `${count} +1` },
    { action: { adjust_count: { delta: -1 } }, label: `${count} −1` },
  ];
  if (target.user_entry) items.push(DELETE_ITEM);
  return items;
}

/**
 * The standalone candidate menu window. The native side positions, shows and
 * hides it, so this page registers its listener, reports that readiness so an
 * opening that arrived earlier can be delivered, renders that target, reports
 * its measured size, and forwards the chosen action. It never takes focus:
 * every press is a mouse press.
 */
export function CandidateMenu() {
  const [target, setTarget] = useState<CandidateMenuTarget | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const loadedAppearance = useCandidateAppearance();
  const appearance = loadedAppearance ?? DEFAULT_CANDIDATE_UI;
  const appearanceStyle = candidateAppearanceStyle(appearance, useSystemColorMode());
  const items = useMemo(() => (target ? menuItems(target) : []), [target]);
  // The candidate window bounds the menu's long axis, so the measured size
  // never needs clamping after the native side sizes the window.
  const limitStyle = useMemo(() => {
    if (!target) return undefined;
    const limit = appearance.layout === "vertical" ? target.max_height : target.max_width;
    if (!limit) return undefined;
    const extent = Math.max(1, limit - FRAME_PADDING_PX);
    return appearance.layout === "vertical" ? { maxHeight: extent } : { maxWidth: extent };
  }, [target, appearance.layout]);

  useEffect(() => {
    // WebView2's own menu would take the focus the host application needs.
    const suppress = (event: Event) => event.preventDefault();
    document.addEventListener("contextmenu", suppress);
    return () => document.removeEventListener("contextmenu", suppress);
  }, []);

  useEffect(() => {
    if (!hasTauri) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<CandidateMenuTarget>(MENU_EVENT, (event) => {
      if (!disposed) setTarget(event.payload);
    })
      .then((dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        unlisten = dispose;
        reportCandidateMenuReady();
      })
      .catch(() => {
        /* the window stays hidden without a target */
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  useLayoutEffect(() => {
    const menu = menuRef.current;
    if (!menu || target?.menu_id === undefined) return;
    // The window is the visible box plus the frame padding, so the box's own
    // content-driven size stays independent of the current window width.
    const bounds = menu.getBoundingClientRect();
    reportCandidateMenuSize(
      target.menu_id,
      Math.ceil(bounds.width) + FRAME_PADDING_PX,
      Math.ceil(bounds.height) + FRAME_PADDING_PX,
    );
  }, [target, appearance.layout]);

  if (!target) return null;

  return (
    <div className="candidate-menu-frame" style={appearanceStyle}>
      <div
        // A new opening remounts the box, so the entrance fade replays while
        // the measured size stays unchanged (opacity does not affect layout).
        key={target.menu_id}
        ref={menuRef}
        className="candidate-menu"
        role="menu"
        data-layout={appearance.layout}
        style={limitStyle}
        aria-label={`候选操作：${target.text}`}
      >
        <div className="candidate-menu-title" title={target.text}>{target.text}</div>
        {items.map((item) => (
          <button
            key={item.label}
            type="button"
            role="menuitem"
            className="candidate-menu-item"
            data-pinned={item.pinned ? "true" : undefined}
            aria-pressed={item.pinned}
            title={item.pinned ? "再次点击取消置顶" : undefined}
            disabled={!target.actionable}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => candidateAction(target.candidate_id, target.snapshot_revision, item.action)}
          >
            {item.label}
            {item.pinned ? <span className="candidate-menu-mark" aria-hidden="true">✓</span> : null}
          </button>
        ))}
      </div>
    </div>
  );
}
