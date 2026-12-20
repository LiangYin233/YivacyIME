import type { ChangeEvent } from "react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import { MAX_DICTIONARY_SOURCE_BYTES, MAX_DICTIONARY_SOURCE_MIB } from "../runtimeContracts";
import type { SettingsContextValue } from "./store";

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

export function useDictionaryImport(
  update: SettingsContextValue["update"],
  showToast: SettingsContextValue["showToast"],
) {
  const { chooseFile, accept, handlePreviewFile } = useResourceImport({
    title: "导入词库",
    filter: { name: "Rime 词典", extensions: ["yaml"] },
    defaultFileName: "词库.dict.yaml",
    suffix: ".dict.yaml",
    maxBytes: MAX_DICTIONARY_SOURCE_BYTES,
    multiple: true,
    invalidTypeMessage: "请选择 .dict.yaml 词典文件",
    invalidSizeMessage: `词库文件为空或超过 ${MAX_DICTIONARY_SOURCE_MIB} MB`,
    onError: (message) => showToast(message, "error"),
  });

  const applyImportedDictionary = async (items: Array<{ fileName: string; path?: string }>) => {
    await update(
      { type: "import_dictionary", paths: items.map(({ fileName, path }) => path ?? fileName) },
      "词库已导入，词库缓存已重新生成；运行中的引擎会自动重启",
    );
  };

  return {
    accept,
    chooseDictionary: () => chooseFile(applyImportedDictionary),
    handlePreviewDictionary: handlePreviewFile(applyImportedDictionary),
  };
}

export function useOctagramImport(
  update: SettingsContextValue["update"],
  showToast: SettingsContextValue["showToast"],
  options?: {
    successMessage?: string;
    onImported?: () => Promise<void>;
  },
) {
  const { chooseFile, accept, handlePreviewFile } = useResourceImport({
    title: "导入 Octagram 模型",
    filter: { name: "Octagram 模型", extensions: ["gram"] },
    defaultFileName: "octagram.gram",
    suffix: ".gram",
    invalidTypeMessage: "请选择 .gram Octagram 模型",
    invalidSizeMessage: "模型文件为空",
    onError: (message) => showToast(message, "error"),
  });
  const successMessage = options && "successMessage" in options
    ? options.successMessage
    : "Octagram 模型已导入，请重启引擎后生效";
  const onImported = options?.onImported;

  const applyImportedModel = async (items: Array<{ fileName: string; path?: string }>) => {
    const first = items[0];
    if (!first) return;
    const ok = await update(
      { type: "import_octagram_model", path: first.path ?? first.fileName },
      successMessage,
    );
    if (ok && onImported) await onImported();
  };

  return {
    accept,
    chooseOctagram: () => chooseFile(applyImportedModel),
    handlePreviewOctagram: handlePreviewFile(applyImportedModel),
  };
}
