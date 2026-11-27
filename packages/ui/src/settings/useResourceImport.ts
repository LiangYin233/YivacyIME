import type { ChangeEvent } from "react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";

export function useResourceImport({
  title,
  filter,
  defaultFileName,
  suffix,
  maxBytes,
  multiple = false,
  invalidTypeMessage,
  invalidSizeMessage,
  onError,
}: {
  title: string;
  filter: { name: string; extensions: string[] };
  defaultFileName: string;
  suffix: string;
  maxBytes?: number;
  multiple?: boolean;
  invalidTypeMessage: string;
  invalidSizeMessage: string;
  onError: (message: string) => void;
}) {
  const hasValidSuffix = (fileName: string) => fileName.toLowerCase().endsWith(suffix);

  const chooseFile = async (apply: (items: Array<{ fileName: string; path: string }>) => Promise<void>) => {
    try {
      const selected = await openFileDialog({ title, multiple, filters: [filter] });
      const paths = Array.isArray(selected) ? selected : typeof selected === "string" ? [selected] : [];
      if (paths.length === 0) return;
      const items = paths.map((path) => ({
        path,
        fileName: path.split(/[\\/]/).pop() || defaultFileName,
      }));
      if (items.some(({ fileName }) => !hasValidSuffix(fileName))) {
        onError(invalidTypeMessage);
        return;
      }
      await apply(items);
    } catch (error) {
      onError(`无法${title}：${String(error)}`);
    }
  };

  const handlePreviewFile = (apply: (items: Array<{ fileName: string; path?: string }>) => Promise<void>) => (event: ChangeEvent<HTMLInputElement>) => {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    if (files.length === 0) return;
    for (const file of files) {
      if (!hasValidSuffix(file.name)) {
        onError(invalidTypeMessage);
        return;
      }
      if (!file.size || (maxBytes !== undefined && file.size > maxBytes)) {
        onError(invalidSizeMessage);
        return;
      }
    }
    void apply(files.map((file) => ({ fileName: file.name })));
  };

  const accept = filter.extensions.map((extension) => `.${extension}`).join(",");

  return { chooseFile, accept, handlePreviewFile };
}
