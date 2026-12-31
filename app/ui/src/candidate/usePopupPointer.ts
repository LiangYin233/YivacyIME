import { useEffect } from "react";
import { invokeCandidate, subscribeEvent } from "../ipc";

const POPUP_TARGET = "[data-candidate-id], .candidate-page-button, .candidate-menu-item";

function isClickable(target: HTMLElement | null): boolean {
  if (!target) return false;
  if (target.matches("button")) return !(target as HTMLButtonElement).disabled;
  return !target.classList.contains("disabled") && target.getAttribute("aria-disabled") !== "true";
}

function hitTarget(point: { x: number; y: number }): HTMLElement | null {
  const hit = document.elementFromPoint(
    point.x / window.devicePixelRatio,
    point.y / window.devicePixelRatio,
  );
  return hit?.closest<HTMLElement>(POPUP_TARGET) ?? null;
}

/** The Windows popup owns mouse input so the embedded renderer can't take TSF focus. */
export function usePopupPointer(eventName: "candidate-pointer" | "candidate-menu-pointer") {
  useEffect(() => {
    let hovered: HTMLElement | null = null;
    let pressed: HTMLElement | null = null;
    let lastPoint: { x: number; y: number } | null = null;
    let lastPointer = false;
    const syncCursor = (next: boolean) => {
      if (next === lastPointer) return;
      lastPointer = next;
      invokeCandidate("candidate_popup_cursor", { pointer: next });
    };
    const unsubscribe = subscribeEvent(eventName, ({ kind, x, y }) => {
      lastPoint = kind === "leave" ? null : { x, y };
      const target = lastPoint ? hitTarget(lastPoint) : null;
      if (target !== hovered) {
        hovered?.removeAttribute("data-hovered");
        if (hovered?.isConnected) {
          hovered.dispatchEvent(new MouseEvent("mouseout", { bubbles: true }));
        }
        hovered = target;
        hovered?.setAttribute("data-hovered", "");
        hovered?.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
      }
      syncCursor(isClickable(target));
      if (kind === "down") {
        pressed = target;
        // Rows select on press. Buttons require a release on the same control.
        target?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true }));
      } else if (kind === "up") {
        if (target === pressed && target?.matches("button")) target.click();
        pressed = null;
      } else if (kind === "leave") {
        pressed = null;
      }
    });
    const observer = typeof MutationObserver === "undefined"
      ? null
      : new MutationObserver(() => {
        if (lastPoint) syncCursor(isClickable(hitTarget(lastPoint)));
      });
    observer?.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["disabled", "aria-disabled", "class"],
    });
    const suppress = (event: Event) => event.preventDefault();
    document.addEventListener("contextmenu", suppress);
    return () => {
      observer?.disconnect();
      hovered?.removeAttribute("data-hovered");
      hovered = null;
      pressed = null;
      lastPoint = null;
      syncCursor(false);
      unsubscribe();
      document.removeEventListener("contextmenu", suppress);
    };
  }, [eventName]);
}
