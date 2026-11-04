import type { ChangeEvent } from "react";
import AddOutlinedIcon from "@mui/icons-material/AddOutlined";
import InfoOutlinedIcon from "@mui/icons-material/InfoOutlined";
import type { DictionaryItem } from "../../types";
import { hasTauri } from "../../ipc";
import { useSettings } from "../store";
import { useResourceImport } from "../useResourceImport";
import { ImportOverlay } from "../components/ImportOverlay";
import { Toggle } from "../components/Toggle";

export function DictionariesPage() {
  const { settings, update, showToast } = useSettings();
  const { busyLabel, importButtonRef, importOverlayRef, withBusyState, chooseFile } = useResourceImport(
    "导入词库", { name: "YVP 词库包", extensions: ["yvp"] }, "导入词库.yvp",
    (message) => showToast(message, "error"),
  );
  const importing = busyLabel !== null;

  const enabledCount = settings.dictionaries.filter((item) => item.enabled).length;
  const dictionaryCount = settings.dictionaries.length;

  const applyImportedDictionary = async (fileName: string, path?: string) => {
    await withBusyState("正在导入词库", async () => {
      await update(
        { type: "import_dictionary", path: path ?? fileName },
        (draft) => {
          draft.dictionaries.push({
            id: `import-${Date.now()}`,
            name: fileName.replace(/\.[^.]+$/, ""),
            entries: 0,
            license: "待确认",
            enabled: true,
            source: fileName,
          });
        },
        "词库已导入，请重启引擎后生效",
      );
    });
  };

  const onPreviewFileSelected = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    if (!file.name.toLowerCase().endsWith(".yvp")) {
      showToast("请选择 .yvp 词库包", "error");
      return;
    }
    if (!file.size || file.size > 64 * 1024 * 1024) {
      showToast("词库文件为空或超过 64 MB", "error");
      return;
    }
    void applyImportedDictionary(file.name);
  };

  const removeDictionary = async (item: DictionaryItem) => {
    if (!window.confirm(`确定移除“${item.name}”吗？词库文件将从本机删除，运行中的引擎将自动重启。`)) return;
    await update(
      { type: "remove_dictionary", id: item.id },
      (draft) => { draft.dictionaries = draft.dictionaries.filter((dictionary) => dictionary.id !== item.id); },
      "词库已移除，设置已更新",
    );
  };

  return (
    <>
      <div className="page-stack" aria-busy={importing} inert={importing}>
        <section className="section-band compact-band">
          <div className="section-copy"><h2>已安装词库</h2><p>词库启用状态会在重启引擎后生效。</p></div>
          {hasTauri ? (
            <button ref={importButtonRef} className="primary-button file-picker-button" type="button" disabled={importing} onClick={() => void chooseFile(applyImportedDictionary)}>
              <span><AddOutlinedIcon fontSize="inherit" /></span> 导入词库
            </button>
          ) : (
            <label className="primary-button file-picker-button" htmlFor="dictionary-file-input"><span><AddOutlinedIcon fontSize="inherit" /></span> 导入词库</label>
          )}
          {!hasTauri ? <input id="dictionary-file-input" className="file-picker-input" type="file" accept=".yvp" onChange={onPreviewFileSelected} /> : null}
        </section>
        <section className="panel table-panel">
          <div className="table-toolbar">
            <div className="table-summary"><strong>{dictionaryCount}</strong> 个词库 <span>·</span> {enabledCount} 个已启用</div>
          </div>
          <div className="dictionary-list">
            {settings.dictionaries.map((item) => (
              <DictionaryRow
                key={item.id}
                item={item}
                onToggle={(enabled) => void update({ type: "dictionary_enabled", id: item.id, enabled }, (draft) => {
                  const target = draft.dictionaries.find((dictionary) => dictionary.id === item.id);
                  if (target) target.enabled = enabled;
                }, enabled ? "词库已启用，请重启引擎后生效" : "词库已停用，请重启引擎后生效")}
                onRemove={() => void removeDictionary(item)}
              />
            ))}
          </div>
        </section>
        <section className="callout">
          <span className="callout-icon"><InfoOutlinedIcon fontSize="inherit" /></span>
          <div><strong>导入前检查</strong><p>应用会检查 YVP 词库包的结构。许可证信息请向词库提供方确认。</p></div>
        </section>
      </div>
      {importing ? (
        <ImportOverlay
          ref={importOverlayRef}
          titleId="dictionary-import-title"
          title="正在导入词库"
          description="正在验证并安装词库，请稍候。"
        />
      ) : null}
    </>
  );
}

function DictionaryRow({
  item,
  onToggle,
  onRemove,
}: {
  item: DictionaryItem;
  onToggle: (enabled: boolean) => void;
  onRemove: () => void;
}) {
  return (
    <div className="dictionary-row">
      <div className="dictionary-symbol">{item.name.slice(0, 1)}</div>
      <div className="dictionary-main"><strong>{item.name}</strong><span>{item.source} · {item.entries === null ? "词库不可用" : `${item.entries.toLocaleString()} 条`}</span></div>
      <span className="license">{item.license}</span>
      <Toggle className="compact-toggle" ariaLabel={`${item.name} 启用词库`} checked={item.enabled} onChange={onToggle} />
      <button className="text-danger" type="button" aria-label={`移除词库 ${item.name}`} onClick={onRemove}>移除</button>
    </div>
  );
}
