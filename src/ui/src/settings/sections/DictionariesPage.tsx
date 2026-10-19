import { useEffect, useRef, useState, type ChangeEvent, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import AddOutlinedIcon from "@mui/icons-material/AddOutlined";
import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import InfoOutlinedIcon from "@mui/icons-material/InfoOutlined";
import MoreHorizOutlinedIcon from "@mui/icons-material/MoreHorizOutlined";
import SearchOutlinedIcon from "@mui/icons-material/SearchOutlined";
import type { DictionaryItem } from "../../types";
import { hasTauri } from "../../ipc";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";

export function DictionariesPage() {
  const { settings, update, showToast } = useSettings();
  const [query, setQuery] = useState("");
  const [importing, setImporting] = useState(false);
  const importButtonRef = useRef<HTMLButtonElement>(null);
  const importOverlayRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (importing) importOverlayRef.current?.focus();
  }, [importing]);

  const enabledCount = settings.dictionaries.filter((item) => item.enabled).length + Number(settings.default_dictionary_enabled);
  const normalizedQuery = query.trim().toLowerCase();
  const visible = settings.dictionaries.filter((item) => item.name.toLowerCase().includes(normalizedQuery));
  const showDefaultDictionary = "yivacy 默认词典 内置默认词典 随应用安装".includes(normalizedQuery);
  const dictionaryCount = settings.dictionaries.length + 1;

  const applyImportedDictionary = async (fileName: string, path?: string) => {
    setImporting(true);
    try {
      await update(
        "settings_import_dictionary",
        path ? { path } : {},
        (draft) => {
          draft.dictionaries.push({
            id: `import-${Date.now()}`,
            name: fileName.replace(/\.[^.]+$/, ""),
            entries: 0,
            hash: "待校验",
            license: "待确认",
            enabled: true,
            source: fileName,
          });
        },
        "词库已导入，请重启引擎后生效",
      );
    } finally {
      setImporting(false);
      window.setTimeout(() => importButtonRef.current?.focus(), 0);
    }
  };

  const chooseAndImport = async () => {
    try {
      const selected = await openFileDialog({
        title: "导入词库",
        multiple: false,
        filters: [{ name: "YVP 词库包", extensions: ["yvp"] }],
      });
      if (typeof selected !== "string") return;
      const fileName = selected.split(/[\\/]/).pop() || "导入词库.yvp";
      await applyImportedDictionary(fileName, selected);
    } catch (error) {
      showToast(`无法导入词库：${String(error)}`, "error");
    }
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
    if (!window.confirm(`确定移除“${item.name}”吗？词库文件将从本机删除。重启引擎后完全生效。`)) return;
    await update(
      "settings_remove_dictionary",
      { id: item.id },
      (draft) => { draft.dictionaries = draft.dictionaries.filter((dictionary) => dictionary.id !== item.id); },
      "词库已移除，请重启引擎后生效",
    );
  };

  const handleOverlayKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    event.preventDefault();
    event.stopPropagation();
  };

  return (
    <>
      <div className="page-stack" aria-busy={importing} inert={importing}>
        <section className="section-band compact-band">
          <div className="section-copy"><h2>已安装词库</h2><p>词库启用状态会在重启引擎后生效；默认词典随应用安装。</p></div>
          {hasTauri ? (
            <button ref={importButtonRef} className="primary-button file-picker-button" type="button" disabled={importing} onClick={() => void chooseAndImport()}>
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
            <div className="search-wrap">
              <span><SearchOutlinedIcon fontSize="inherit" /></span>
              <input placeholder="搜索词库" aria-label="搜索词库" value={query} onChange={(event) => setQuery(event.target.value)} />
            </div>
          </div>
          <div className="dictionary-list">
            {showDefaultDictionary ? (
              <div className="dictionary-row">
                <div className="dictionary-symbol">Y</div>
                <div className="dictionary-main"><strong>Yivacy 默认词典</strong><span>随应用安装 · 内置拼音词汇</span></div>
                <div className="dictionary-details"><span>内置词库</span><span className="license">随应用安装</span></div>
                <Toggle
                  className="compact-toggle"
                  checked={settings.default_dictionary_enabled}
                  ariaLabel="启用默认词典"
                  onChange={(enabled) => void update("settings_set_default_dictionary_enabled", { enabled }, (draft) => {
                    draft.default_dictionary_enabled = enabled;
                  }, enabled ? "默认词典已启用，请重启引擎后生效" : "默认词典已停用，请重启引擎后生效")}
                />
                <div className="dictionary-actions" aria-hidden="true" />
              </div>
            ) : null}
            {visible.map((item) => (
              <DictionaryRow
                key={item.id}
                item={item}
                onToggle={(enabled) => void update("settings_set_dictionary_enabled", { id: item.id, enabled }, (draft) => {
                  const target = draft.dictionaries.find((dictionary) => dictionary.id === item.id);
                  if (target) target.enabled = enabled;
                }, enabled ? "词库已启用，请重启引擎后生效" : "词库已停用，请重启引擎后生效")}
                onInfo={() => showToast(`${item.name} · ${item.hash}`)}
                onRemove={() => void removeDictionary(item)}
              />
            ))}
            {!showDefaultDictionary && visible.length === 0 ? (
              <div className="empty-state" role="status">没有匹配的词库</div>
            ) : null}
          </div>
        </section>
        <section className="callout">
          <span className="callout-icon"><InfoOutlinedIcon fontSize="inherit" /></span>
          <div><strong>导入前检查</strong><p>支持经过校验的 YVP 词库包。来源 hash 和许可证信息会随包一起记录。</p></div>
          <button className="text-button" onClick={() => showToast("YVP 词库包需包含来源 hash 和许可证信息")}>了解格式 <ArrowForwardOutlinedIcon fontSize="inherit" /></button>
        </section>
      </div>
      {importing ? (
        <div
          ref={importOverlayRef}
          className="dictionary-import-overlay"
          role="dialog"
          aria-modal="true"
          aria-labelledby="dictionary-import-title"
          tabIndex={-1}
          onKeyDown={handleOverlayKeyDown}
        >
          <div className="dictionary-import-card">
            <span className="dictionary-import-spinner" aria-hidden="true" />
            <strong id="dictionary-import-title">正在导入词库</strong>
            <p>正在验证并安装词库，请稍候。</p>
          </div>
        </div>
      ) : null}
    </>
  );
}

function DictionaryRow({
  item,
  onToggle,
  onInfo,
  onRemove,
}: {
  item: DictionaryItem;
  onToggle: (enabled: boolean) => void;
  onInfo: () => void;
  onRemove: () => void;
}) {
  const [menuOpen, setMenuOpen] = useState(false);
  const actionsRef = useRef<HTMLDivElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuButtonRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!menuOpen) return;
    menuRef.current?.querySelector<HTMLButtonElement>("[role='menuitem']")?.focus();
    const closeOnOutsidePointer = (event: PointerEvent) => {
      if (event.target instanceof Node && !actionsRef.current?.contains(event.target)) setMenuOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      setMenuOpen(false);
      menuButtonRef.current?.focus();
    };
    document.addEventListener("pointerdown", closeOnOutsidePointer);
    document.addEventListener("keydown", closeOnEscape);
    return () => {
      document.removeEventListener("pointerdown", closeOnOutsidePointer);
      document.removeEventListener("keydown", closeOnEscape);
    };
  }, [menuOpen]);

  const showInfo = () => {
    setMenuOpen(false);
    menuButtonRef.current?.focus();
    onInfo();
  };

  const remove = () => {
    setMenuOpen(false);
    menuButtonRef.current?.focus();
    onRemove();
  };

  const navigateMenu = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!(event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Home" || event.key === "End")) return;
    event.preventDefault();
    const items = Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>("[role='menuitem']") ?? []);
    if (!items.length) return;
    const currentIndex = items.indexOf(document.activeElement as HTMLButtonElement);
    if (event.key === "Home") items[0].focus();
    else if (event.key === "End") items[items.length - 1].focus();
    else if (event.key === "ArrowDown") items[(currentIndex + 1 + items.length) % items.length].focus();
    else items[(currentIndex <= 0 ? items.length : currentIndex) - 1].focus();
  };

  return (
    <div className={`dictionary-row ${menuOpen ? "dictionary-row-menu-open" : ""}`}>
      <div className="dictionary-symbol">{item.name.slice(0, 1)}</div>
      <div className="dictionary-main"><strong>{item.name}</strong><span>{item.source} · {item.entries.toLocaleString()} 条</span></div>
      <div className="dictionary-details"><span>{item.hash}</span><span className="license">{item.license}</span></div>
      <Toggle className="compact-toggle" ariaLabel={`${item.name} 启用词库`} checked={item.enabled} onChange={onToggle} />
      <div className="dictionary-actions" ref={actionsRef}>
        <button
          ref={menuButtonRef}
          className="row-menu"
          type="button"
          title="更多操作"
          aria-label={`${item.name}：更多操作`}
          aria-haspopup="menu"
          aria-expanded={menuOpen}
          aria-controls={menuOpen ? `dictionary-menu-${item.id}` : undefined}
          onClick={() => setMenuOpen((current) => !current)}
        >
          <MoreHorizOutlinedIcon fontSize="inherit" />
        </button>
        {menuOpen ? (
          <div ref={menuRef} id={`dictionary-menu-${item.id}`} className="dictionary-menu" role="menu" onKeyDown={navigateMenu}>
            <button type="button" role="menuitem" onClick={showInfo}>查看词库信息</button>
            <button className="dictionary-menu-remove" type="button" role="menuitem" onClick={remove}>移除词库</button>
          </div>
        ) : null}
      </div>
    </div>
  );
}
