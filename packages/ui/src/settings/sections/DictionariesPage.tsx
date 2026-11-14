import type { ChangeEvent } from "react";
import InfoOutlinedIcon from "@mui/icons-material/InfoOutlined";
import LibraryBooksOutlinedIcon from "@mui/icons-material/LibraryBooksOutlined";
import type { DictionaryItem } from "../../types";
import { useSettings } from "../store";
import { useResourceImport } from "../useResourceImport";
import { FileImportSection } from "../components/FileImportSection";
import { ImportOverlay } from "../components/ImportOverlay";

export function DictionariesPage() {
  const { settings, update, showToast } = useSettings();
  const { busyLabel, importButtonRef, importOverlayRef, withBusyState, chooseFile, accept } = useResourceImport(
    "导入词库", { name: "Rime 词典", extensions: ["yaml"] }, "词库.dict.yaml",
    (message) => showToast(message, "error"),
  );
  const importing = busyLabel !== null;
  const dictionaries = settings.dictionaries;
  const staleCount = dictionaries.filter((item) => item.stale).length;

  const applyImportedDictionary = async (fileName: string, path?: string) => {
    if (!fileName.toLowerCase().endsWith(".dict.yaml")) {
      showToast("请选择 .dict.yaml 词典文件", "error");
      return;
    }
    await withBusyState("正在导入词库", async () => {
      await update(
        { type: "import_dictionary", path: path ?? fileName },
        (draft) => {
          const name = fileName.replace(/\.dict\.yaml$/i, "");
          draft.dictionaries = [
            ...draft.dictionaries.filter((item) => item.file !== fileName),
            { file: fileName, name, rows: null, stale: true },
          ].sort((left, right) => left.file.localeCompare(right.file));
        },
        "词库已导入，词库缓存已重新生成；运行中的引擎会自动重启",
      );
    });
  };

  const onPreviewFileSelected = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    if (!file.name.toLowerCase().endsWith(".dict.yaml")) {
      showToast("请选择 .dict.yaml 词典文件", "error");
      return;
    }
    if (!file.size || file.size > 64 * 1024 * 1024) {
      showToast("词库文件为空或超过 64 MB", "error");
      return;
    }
    void applyImportedDictionary(file.name);
  };

  const removeDictionary = async (item: DictionaryItem) => {
    if (!window.confirm(`确定移除“${item.name}”吗？词库文件将从本机删除，并重新生成词库缓存；运行中的引擎会自动重启。`)) return;
    await update(
      { type: "remove_dictionary", file: item.file },
      (draft) => { draft.dictionaries = draft.dictionaries.filter((dictionary) => dictionary.file !== item.file); },
      "词库已移除，词库缓存已重新生成；运行中的引擎会自动重启",
    );
  };

  const rebuildDictionary = async () => {
    if (!window.confirm("重新生成会把全部 .dict.yaml 合并为一个词库，运行中的引擎会自动重启。确定继续吗？")) return;
    await withBusyState("正在重新生成词库", async () => {
      await update(
        { type: "rebuild_dictionary" },
        (draft) => { draft.dictionaries = draft.dictionaries.map((item) => ({ ...item, stale: false })); },
        "词库已重新生成；运行中的引擎会自动重启",
      );
    });
  };

  return (
    <>
      <div className="page-stack" aria-busy={importing} inert={importing}>
        <section className="section-band compact-band">
          <div className="section-copy">
            <h2>词库文件</h2>
          </div>
          <div className="button-row">
            <FileImportSection
              label="导入词库"
              inputId="dictionary-file-input"
              accept={accept}
              disabled={importing}
              buttonRef={importButtonRef}
              onChoose={() => void chooseFile(applyImportedDictionary)}
              onPreviewFileSelected={onPreviewFileSelected}
            />
            <button
              className="text-button"
              type="button"
              disabled={importing}
              aria-label="重新生成词库缓存"
              onClick={() => void rebuildDictionary()}
            >
              重新生成
            </button>
          </div>
        </section>
        <section className="panel table-panel" aria-label="词库文件列表">
          <div className="table-toolbar">
            <div className="table-summary">
              <strong>{dictionaries.length}</strong> 个文件
              {staleCount ? <><span>·</span> {staleCount} 个待重新生成</> : null}
            </div>
          </div>
          {dictionaries.length ? (
            <div className="dictionary-list">
              {dictionaries.map((item) => (
                <div className="dictionary-row" key={item.file}>
                  <div className="dictionary-symbol">{item.name.slice(0, 1)}</div>
                  <div className="dictionary-main">
                    <strong>{item.name}</strong>
                    <span>
                      {item.file} · {item.rows === null ? "尚未生成" : `${item.rows.toLocaleString()} 条`}
                    </span>
                  </div>
                  {item.stale ? <span className="license">需重新生成</span> : null}
                  <button
                    className="text-danger"
                    type="button"
                    disabled={importing}
                    aria-label={`移除词库 ${item.name}`}
                    onClick={() => void removeDictionary(item)}
                  >
                    移除
                  </button>
                </div>
              ))}
            </div>
          ) : (
            <div className="empty-state dictionary-empty">
              <LibraryBooksOutlinedIcon fontSize="large" />
              <strong>还没有词库文件</strong>
            </div>
          )}
        </section>
        <section className="callout">
          <span className="callout-icon"><InfoOutlinedIcon fontSize="inherit" /></span>
          <div>
            <strong>合并为一个词库</strong>
            <p>
              所有 .dict.yaml 会合并成一个缓存，没有逐个启用或停用；同码同词取最大权重。没有词库时缓存为空。
              许可证见应用安装目录下的 assets/dictionary/LICENSES。
            </p>
          </div>
        </section>
      </div>
      {importing ? (
        <ImportOverlay
          ref={importOverlayRef}
          titleId="dictionary-import-title"
          title={busyLabel ?? "正在导入词库"}
          description="正在解析词库并重新生成缓存，请稍候。"
        />
      ) : null}
    </>
  );
}
