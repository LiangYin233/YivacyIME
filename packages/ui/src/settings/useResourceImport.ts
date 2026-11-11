import { useEffect, useRef, useState } from "react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";

export function useResourceImport(
  title: string,
  filter: { name: string; extensions: string[] },
  defaultFileName: string,
  onError: (message: string) => void,
) {
  const [busyLabel, setBusyLabel] = useState<string | null>(null);
  const importButtonRef = useRef<HTMLButtonElement>(null);
  const importOverlayRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (busyLabel) importOverlayRef.current?.focus();
  }, [busyLabel]);

  const withBusyState = async (label: string, action: () => Promise<void>) => {
    setBusyLabel(label);
    try {
      await action();
    } finally {
      setBusyLabel(null);
      window.setTimeout(() => importButtonRef.current?.focus(), 0);
    }
  };

  const chooseFile = async (apply: (fileName: string, path: string) => Promise<void>) => {
    try {
      const selected = await openFileDialog({ title, multiple: false, filters: [filter] });
      if (typeof selected !== "string") return;
      await apply(selected.split(/[\\/]/).pop() || defaultFileName, selected);
    } catch (error) {
      onError(`无法${title}：${String(error)}`);
    }
  };

  const accept = filter.extensions.map((extension) => `.${extension}`).join(",");
  const hasAcceptedExtension = (fileName: string) =>
    filter.extensions.some((extension) => fileName.toLowerCase().endsWith(`.${extension}`));

  return { busyLabel, importButtonRef, importOverlayRef, withBusyState, chooseFile, accept, hasAcceptedExtension };
}
