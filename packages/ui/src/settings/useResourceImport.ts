import type { ChangeEvent } from "react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";

export function useResourceImport({
  title,
  filter,
  defaultFileName,
  suffix,
  maxBytes,
  invalidTypeMessage,
  invalidSizeMessage,
  onError,
}: {
  title: string;
  filter: { name: string; extensions: string[] };
  defaultFileName: string;
  suffix: string;
  maxBytes?: number;
  invalidTypeMessage: string;
  invalidSizeMessage: string;
  onError: (message: string) => void;
}) {
  const hasValidSuffix = (fileName: string) => fileName.toLowerCase().endsWith(suffix);

  const chooseFile = async (apply: (fileName: string, path: string) => Promise<void>) => {
    try {
      const selected = await openFileDialog({ title, multiple: false, filters: [filter] });
      if (typeof selected !== "string") return;
      const fileName = selected.split(/[\\/]/).pop() || defaultFileName;
      if (!hasValidSuffix(fileName)) {
        onError(invalidTypeMessage);
        return;
      }
      await apply(fileName, selected);
    } catch (error) {
      onError(`无法${title}：${String(error)}`);
    }
  };

  const handlePreviewFile = (apply: (fileName: string) => Promise<void>) => (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    if (!hasValidSuffix(file.name)) {
      onError(invalidTypeMessage);
      return;
    }
    if (!file.size || (maxBytes !== undefined && file.size > maxBytes)) {
      onError(invalidSizeMessage);
      return;
    }
    void apply(file.name);
  };

  const accept = filter.extensions.map((extension) => `.${extension}`).join(",");

  return { chooseFile, accept, handlePreviewFile };
}
