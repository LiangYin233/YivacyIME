import InfoOutlinedIcon from "@mui/icons-material/InfoOutlined";
import LibraryBooksOutlinedIcon from "@mui/icons-material/LibraryBooksOutlined";
import WarningAmberOutlinedIcon from "@mui/icons-material/WarningAmberOutlined";
import { useState } from "react";
import { useSettings } from "../store";
import { useDictionaryImport } from "../useResourceImport";
import { FileImportSection } from "../components/FileImportSection";

export function DictionaryImportButton() {
  const { blocking, update, showToast } = useSettings();
  const { accept, chooseDictionary, handlePreviewDictionary } = useDictionaryImport(update, showToast);
  return (
    <FileImportSection
      label="导入词库"
      inputId="dictionary-file-input"
      accept={accept}
      multiple
      disabled={blocking !== null}
      onChoose={() => void chooseDictionary()}
      onPreviewFileSelected={handlePreviewDictionary}
    />
  );
}

export function DictionariesPage() {
  const { settings, blocking, update, setActiveSection } = useSettings();
  const busy = blocking !== null;
  const dictionaries = settings.dictionaries;
  const staleCount = dictionaries.filter((item) => item.stale).length;
  const hasZeroRowDictionary = dictionaries.some((item) => item.rows === 0);

  const [checked, setChecked] = useState(() => new Set<string>());
  const selected = dictionaries.filter(({ file }) => checked.has(file)).map(({ file }) => file);
  const removeSelected = async () => {
    const all = selected.length === dictionaries.length ? "移除后词库将为空。" : "";
    if (!window.confirm(
      `确定从本机删除以下 ${selected.length} 个词库文件吗？${all}\n`
      + `不影响用户词条和动态调频。将重新生成缓存并重启运行中的引擎。\n\n${selected.join("\n")}`,
    )) return;
    await update({ type: "remove_dictionary", files: selected }, "所选词库已移除，缓存已重新生成");
    setChecked(new Set());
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
      <section className="panel table-panel" aria-label="词库文件列表">
        <div className="lm-panel-header">
          <div className="lm-panel-heading">
            <h2>词库文件</h2>
            <div className="table-summary">
              <strong>{dictionaries.length}</strong> 个文件
              {staleCount ? <><span>·</span> {staleCount} 个待重新生成</> : null}
            </div>
          </div>
          <div className="dictionary-actions">
            <button className="text-button" type="button" disabled={busy} onClick={() => void rebuildDictionary()}>
              重新生成词库缓存
            </button>
            {dictionaries.length > 0 && (
              <button className="text-danger" type="button" disabled={busy || !selected.length} onClick={() => void removeSelected()}>
                移除所选（{selected.length}）
              </button>
            )}
          </div>
        </div>
        {dictionaries.length ? (
          <div className="dictionary-list">
            {dictionaries.map((item) => (
              <label className="dictionary-row" key={item.file}>
                <input
                  type="checkbox"
                  disabled={busy}
                  checked={checked.has(item.file)}
                  onChange={(event) => {
                    const next = new Set(selected);
                    if (event.target.checked) next.add(item.file);
                    else next.delete(item.file);
                    setChecked(next);
                  }}
                />
                <span className="dictionary-symbol">{item.name.slice(0, 1)}</span>
                <span className="dictionary-main">
                  <strong>{item.name}</strong>
                  <span>
                    {item.file} · {item.rows === null ? (item.stale ? "尚未生成" : "条数未知") : `${item.rows.toLocaleString()} 条`}
                  </span>
                </span>
                {item.stale ? <span className="license">需重新生成</span> : null}
              </label>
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
