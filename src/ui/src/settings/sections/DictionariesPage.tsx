import { useState } from "react";
import type { DictionaryItem } from "../../types";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";

export function DictionariesPage() {
  const { settings, update, showToast } = useSettings();
  const [query, setQuery] = useState("");

  const enabledCount = settings.dictionaries.filter((item) => item.enabled).length;
  const normalizedQuery = query.toLowerCase();
  const visible = settings.dictionaries.filter((item) => item.name.toLowerCase().includes(normalizedQuery));

  const importDictionary = () => {
    const alias = window.prompt("输入词库路径别名", "imports/my-dictionary.yvp");
    if (!alias) return;
    void update(
      "settings_import_dictionary",
      { path_alias: alias },
      (draft) => {
        draft.dictionaries.push({ id: `import-${Date.now()}`, name: "新导入词库", entries: 0, hash: "待校验", license: "待确认", enabled: false, source: alias });
      },
      "导入任务已提交",
    );
  };

  return (
    <div className="page-stack">
      <section className="section-band compact-band">
        <div className="section-copy"><span className="section-kicker">PACK REGISTRY</span><h2>已安装词库</h2><p>词库替换会经过校验并在下一次会话加载，当前输入不会被中断。</p></div>
        <button className="primary-button" id="dictionary-import" onClick={importDictionary}><span>＋</span> 导入词库</button>
      </section>
      <section className="panel table-panel">
        <div className="table-toolbar">
          <div className="table-summary"><strong>{settings.dictionaries.length}</strong> 个词库 <span>·</span> {enabledCount} 个已启用</div>
          <div className="search-wrap">
            <span>⌕</span>
            <input placeholder="搜索词库" aria-label="搜索词库" value={query} onChange={(event) => setQuery(event.target.value)} />
          </div>
        </div>
        <div className="dictionary-list">
          {visible.map((item) => (
            <DictionaryRow
              key={item.id}
              item={item}
              onToggle={(enabled) => void update("settings_set_dictionary_enabled", { id: item.id, enabled }, (draft) => {
                const target = draft.dictionaries.find((dictionary) => dictionary.id === item.id);
                if (target) target.enabled = enabled;
              }, enabled ? "词库已启用" : "词库已停用")}
              onInfo={() => showToast(`${item.name} · ${item.hash}`)}
            />
          ))}
        </div>
      </section>
      <section className="callout">
        <span className="callout-icon">i</span>
        <div><strong>导入前检查</strong><p>支持经过校验的 YVP 词库包。来源 hash 和许可证信息会随包一起记录。</p></div>
        <button className="text-button" onClick={() => showToast("YVP 词库包需包含 profile、来源 hash 和许可证信息")}>了解格式 →</button>
      </section>
    </div>
  );
}

function DictionaryRow({ item, onToggle, onInfo }: { item: DictionaryItem; onToggle: (enabled: boolean) => void; onInfo: () => void }) {
  return (
    <div className="dictionary-row">
      <div className="dictionary-symbol">{item.name.slice(0, 1)}</div>
      <div className="dictionary-main"><strong>{item.name}</strong><span>{item.source} · {item.entries.toLocaleString()} 条</span></div>
      <div className="dictionary-details"><span>{item.hash}</span><span className="license">{item.license}</span></div>
      <Toggle className="compact-toggle" checked={item.enabled} onChange={onToggle} />
      <button className="row-menu" title="查看词库信息" aria-label="查看词库信息" onClick={onInfo}>⋯</button>
    </div>
  );
}
