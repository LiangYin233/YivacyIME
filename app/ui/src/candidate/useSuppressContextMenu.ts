import { useEffect } from "react";

export function useSuppressContextMenu() {
  useEffect(() => {
    // WebView2's own menu would take the focus the host application needs.
    const suppress = (event: Event) => event.preventDefault();
    document.addEventListener("contextmenu", suppress);
    return () => document.removeEventListener("contextmenu", suppress);
  }, []);
}
