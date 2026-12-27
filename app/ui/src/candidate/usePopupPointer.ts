import { useEffect } from "react";
import { subscribeEvent } from "../ipc";

const POPUP_TARGET = "[data-candidate-id], .candidate-page-button, .candidate-menu-item";

/** The Windows popup owns mouse input so the embedded renderer can't take TSF focus. */
export function usePopupPointer(eventName: "candidate-pointer" | "candidate-menu-pointer") {
  useEffect(() => {
    let hovered: HTMLElement | null = null;
    let pressed: HTMLElement | null = null;
    const unsubscribe = subscribeEvent(eventName, ({ kind, x, y }) => {
      const hit = kind === "leave" ? null : document.elementFromPoint(
        x / window.devicePixelRatio, y / window.devicePixelRatio,
      );
      const target = hit?.closest<HTMLElement>(POPUP_TARGET) ?? null;
      if (target !== hovered) {
        hovered?.removeAttribute("data-hovered");
        if (hovered?.isConnected) {
          hovered.dispatchEvent(new MouseEvent("mouseout", { bubbles: true }));
        }
        hovered = target;
        hovered?.setAttribute("data-hovered", "");
        hovered?.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
      }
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
    const suppress = (event: Event) => event.preventDefault();
    document.addEventListener("contextmenu", suppress);
    return () => {
      hovered?.removeAttribute("data-hovered");
      hovered = null;
      pressed = null;
      unsubscribe();
      document.removeEventListener("contextmenu", suppress);
    };
  }, [eventName]);
}
