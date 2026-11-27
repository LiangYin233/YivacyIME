import InfoOutlinedIcon from "@mui/icons-material/InfoOutlined";
import LibraryBooksOutlinedIcon from "@mui/icons-material/LibraryBooksOutlined";
import WarningAmberOutlinedIcon from "@mui/icons-material/WarningAmberOutlined";
import type { DictionaryItem } from "../../types";
import { useSettings } from "../store";
import { useDictionaryImport } from "../useResourceImport";
import { FileImportSection } from "../components/FileImportSection";

export function DictionariesPage() {
  const { settings, blocking, update, showToast, setActiveSection } = useSettings();
  const busy = blocking !== null;
  const { accept, chooseDictionary, handlePreviewDictionary } = useDictionaryImport(update, showToast);
  const dictionaries = settings.dictionaries;
  const staleCount = dictionaries.filter((item) => item.stale).length;
  const hasZeroRowDictionary = dictionaries.some((item) => item.rows === 0);

  const removeDictionary = async (item: DictionaryItem) => {
    if (!window.confirm(`确定移除“${item.name}”吗？词库文件将从本机删除，并重新生成词库缓存；运行中的引擎会自动重启。`)) return;
    await update(
      { type: "remove_dictionary", file: item.file },
      "词库已移除，词库缓存已重新生成；运行中的引擎会自动重启",
    );
  };

  const rebuildDictionary = async () => {
    if (!window.confirm("重新生成会把全部 .dict.yaml 合并为一个词库，运行中的引擎会自动重启。确定继续吗？")) return;
    await update(
      { type: "rebuild_dictionary" },
      "词库已重新生成；运行中的引擎会自动重启",
    );
  };

  return (
    <div className="page-stack">
      <section className="section-band compact-band">
        <div className="section-copy">
          <h2>词库文件</h2>
        </div>
        <div className="button-row">
          <FileImportSection
            label="导入词库"
            inputId="dictionary-file-input"
            accept={accept}
            multiple
            disabled={busy}
            onChoose={() => void chooseDictionary()}
            onPreviewFileSelected={handlePreviewDictionary}
          />
          <button
            className="text-button"
            type="button"
            disabled={busy}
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
                  disabled={busy}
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
            <button
              type="button"
              className="text-button"
              disabled={busy}
              onClick={() => setActiveSection("guide")}
            >
              打开分步导入引导
            </button>
          </div>
        )}
      </section>
      {hasZeroRowDictionary ? (
        <section className="callout" role="status">
          <span className="callout-icon"><WarningAmberOutlinedIcon fontSize="inherit" /></span>
          <div>
            <strong>部分词库尚未解析出词条（0 条）</strong>
            <p>
              如果该文件只是包含 import_tables 的索引入口，或使用了带分号辅助码的非纯全拼格式，请改为导入词库子目录（如 cn_dicts/、dicts/）下的纯全拼分表 .dict.yaml 文件。
            </p>
          </div>
        </section>
      ) : null}
      <section className="callout">
        <span className="callout-icon"><InfoOutlinedIcon fontSize="inherit" /></span>
        <div>
          <strong>合并为一个词库</strong>
          <p>
            所有 .dict.yaml 会合并成一个缓存，没有逐个启用或停用；同码同词取最大权重。没有词库时缓存为空。
          </p>
        </div>
      </section>
    </div>
  );
}
