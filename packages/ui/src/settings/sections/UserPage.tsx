import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from "react";
import { open as openFileDialog, save as saveFileDialog } from "@tauri-apps/plugin-dialog";
import AddOutlinedIcon from "@mui/icons-material/AddOutlined";
import ArrowBackOutlinedIcon from "@mui/icons-material/ArrowBackOutlined";
import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import CloseOutlinedIcon from "@mui/icons-material/CloseOutlined";
import LockOutlinedIcon from "@mui/icons-material/LockOutlined";
import { hasTauri, invokeSettings } from "../../ipc";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { SettingsSelect } from "../components/SettingsSelect";
import { CandidateOverridePanel } from "./CandidateOverridePanel";
import { MAX_USER_DICTIONARY_PAGE_SIZE } from "../../runtimeContracts";
import { useSettings } from "../store";
import type {
  UserDictionaryCounts, UserDictionaryLayer, UserDictionaryPage as UserDictionaryPageData,
  UserDictionarySort,
} from "../../types";

const SORT_OPTIONS: { value: UserDictionarySort; label: string }[] = [
  { value: "frequency", label: "调频顺序" },
  { value: "insertion", label: "加入顺序" },
  { value: "alphabetical", label: "字母顺序" },
];

const SEARCH_DEBOUNCE_MS = 200;

type UserTabId = "permanent" | "frequency" | "overrides";

const USER_TABS: { id: UserTabId; label: string }[] = [
  { id: "permanent", label: "永久词条" },
  { id: "frequency", label: "智能调频" },
  { id: "overrides", label: "候选干预" },
];

function isUserDictionarySort(value: string): value is UserDictionarySort {
  return SORT_OPTIONS.some((option) => option.value === value);
}

const LAYER_META: Record<UserDictionaryLayer, {
  countKey: keyof UserDictionaryCounts;
  title: string;
  frequencyHeader: string;
  emptyText: string;
}> = {
  permanent: {
    countKey: "permanent_count",
    title: "用户词典记忆",
    frequencyHeader: "频次",
    emptyText: "暂无永久词条",
  },
  frequency: {
    countKey: "frequency_count",
    title: "智能调频记忆",
    frequencyHeader: "使用次数",
    emptyText: "暂无调频记录",
  },
};

export function UserPage() {
  const { engineGeneration, runUserDictionaryTransfer, showToast } = useSettings();
  const [counts, setCounts] = useState<UserDictionaryCounts | null>(null);
  const [candidateCount, setCandidateCount] = useState<number | null>(null);
  const [refreshEpoch, setRefreshEpoch] = useState(0);
  const [candidateRefreshEpoch, setCandidateRefreshEpoch] = useState(0);
  const [activeTab, setActiveTab] = useState<UserTabId>("permanent");
  const [confirmingClear, setConfirmingClear] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const countsRequestGeneration = useRef(0);
  const tabRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const refreshCounts = useCallback(async () => {
    const requestGeneration = countsRequestGeneration.current + 1;
    countsRequestGeneration.current = requestGeneration;
    const remote = await invokeSettings(
      "settings_get_user_dictionary_counts",
      undefined,
      (message) => {
        if (requestGeneration === countsRequestGeneration.current) showToast(message, "error");
      },
    );
    if (requestGeneration === countsRequestGeneration.current && remote !== undefined) {
      setCounts(remote);
      setRefreshEpoch((epoch) => epoch + 1);
    }
  }, [showToast]);

  useEffect(() => { void refreshCounts(); }, [refreshCounts, engineGeneration]);

  const setLayerCount = useCallback((layer: UserDictionaryLayer, totalCount: number) => {
    const key = LAYER_META[layer].countKey;
    setCounts((current) => current && current[key] !== totalCount ? { ...current, [key]: totalCount } : current);
  }, []);

  const refreshData = async () => {
    if (refreshing) return;
    setRefreshing(true);
    setCandidateRefreshEpoch((epoch) => epoch + 1);
    try {
      await refreshCounts();
    } finally {
      setRefreshing(false);
    }
  };

  const clearUserDictionary = async () => {
    if (clearing) return;
    setClearing(true);
    try {
      const cleared = await invokeSettings(
        "settings_clear_user_dictionary",
        { scope: "all" },
        (message) => showToast(message, "error"),
      );
      if (!cleared) return;
      await refreshCounts();
      setConfirmingClear(false);
      showToast("用户词典已清空");
    } finally {
      setClearing(false);
    }
  };

  const requireDesktop = (action: string) => {
    if (hasTauri) return true;
    showToast(`请在桌面应用中${action}`, "error");
    return false;
  };

  const importDictionary = async () => {
    if (!requireDesktop("导入词典")) return;
    try {
      const path = await openFileDialog({
        title: "导入词典",
        filters: [{ name: "词典文件", extensions: ["yaml"] }],
      });
      if (typeof path !== "string") return;
      await runUserDictionaryTransfer("正在导入词典", async () => {
        const report = await invokeSettings("settings_import_user_dictionary", { path }, (message) => showToast(message, "error"));
        if (!report) return;
        await refreshCounts();
        showToast(`新增 ${report.added} 条，计入调频 ${report.frequency_updates} 条，跳过重复 ${report.duplicates} 条、不支持 ${report.unsupported} 条`);
      });
    } catch (error) {
      showToast(`无法导入词典：${String(error)}`, "error");
    }
  };

  const exportDictionary = async () => {
    if (!requireDesktop("导出词典")) return;
    try {
      const path = await saveFileDialog({
        title: "导出词典",
        defaultPath: "yivacy-user.dict.yaml",
        filters: [{ name: "词典文件", extensions: ["yaml"] }],
      });
      if (!path) return;
      await runUserDictionaryTransfer("正在导出词典", async () => {
        const skipped = await invokeSettings("settings_export_user_dictionary", { path }, (message) => showToast(message, "error"));
        if (skipped === undefined) return;
        showToast(skipped ? `词典已导出，跳过不支持的词条 ${skipped} 条` : "词典已导出");
      });
    } catch (error) {
      showToast(`无法导出词典：${String(error)}`, "error");
    }
  };

  const exportUserData = async () => {
    if (!requireDesktop("备份用户数据")) return;
    try {
      const path = await saveFileDialog({
        title: "导出用户数据",
        defaultPath: "yivacy-user-data.json",
        filters: [{ name: "JSON 文件", extensions: ["json"] }],
      });
      if (!path) return;
      const exported = await invokeSettings(
        "settings_export_user_data",
        { path },
        (message) => showToast(message, "error"),
      );
      if (exported) showToast("用户数据已导出");
    } catch (error) {
      showToast(`无法导出用户数据：${String(error)}`, "error");
    }
  };

  const handleTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    let nextIndex: number | null = null;
    if (event.key === "ArrowRight") nextIndex = (index + 1) % USER_TABS.length;
    else if (event.key === "ArrowLeft") nextIndex = (index + USER_TABS.length - 1) % USER_TABS.length;
    else if (event.key === "Home") nextIndex = 0;
    else if (event.key === "End") nextIndex = USER_TABS.length - 1;
    if (nextIndex === null) return;
    event.preventDefault();
    const nextTab = USER_TABS[nextIndex];
    setActiveTab(nextTab.id);
    tabRefs.current[nextIndex]?.focus();
  };

  const tabCount: Record<UserTabId, number | null> = {
    permanent: counts?.permanent_count ?? null,
    frequency: counts?.frequency_count ?? null,
    overrides: candidateCount,
  };

  return (
    <div className="page-stack user-page">
      <section className="section-band compact-band user-dictionary-band" aria-label="用户数据常用操作">
        <div className="button-row user-dictionary-actions">
          <button className="primary-button" id="user-dictionary-import" disabled={!counts} onClick={() => void importDictionary()}>
            <AddOutlinedIcon fontSize="inherit" />
            <span>导入词典</span>
          </button>
          <button className="secondary-button" id="user-dictionary-export" disabled={!counts} onClick={() => void exportDictionary()}>导出词典</button>
          <button className="secondary-button" id="user-export" disabled={!counts} onClick={() => void exportUserData()}>备份用户数据</button>
          <button className="secondary-button" id="user-refresh" disabled={refreshing} onClick={() => void refreshData()}>
            {refreshing ? "正在刷新…" : "刷新数据"}
          </button>
        </div>
      </section>

      <div className="user-tabs" role="tablist" aria-label="用户词典数据分类">
        {USER_TABS.map((tab, index) => {
          const count = tabCount[tab.id];
          return (
            <button
              key={tab.id}
              ref={(element) => { tabRefs.current[index] = element; }}
              className="user-tab"
              id={`user-tab-${tab.id}`}
              type="button"
              role="tab"
              aria-selected={activeTab === tab.id}
              aria-controls={`user-panel-${tab.id}`}
              aria-label={count !== null && count > 0 ? `${tab.label}，${count.toLocaleString()} 条` : undefined}
              tabIndex={activeTab === tab.id ? 0 : -1}
              onClick={() => setActiveTab(tab.id)}
              onKeyDown={(event) => handleTabKeyDown(event, index)}
            >
              <span>{tab.label}</span>
              {count !== null && count > 0 ? <span className="user-tab-count" aria-hidden="true">{count.toLocaleString()}</span> : null}
            </button>
          );
        })}
      </div>

      <section
        className="user-tab-panel"
        id="user-panel-permanent"
        role="tabpanel"
        aria-labelledby="user-tab-permanent"
        tabIndex={0}
        hidden={activeTab !== "permanent"}
      >
        {counts ? (
          <DictionaryLayerTable layer="permanent" totalCount={counts.permanent_count} refreshEpoch={refreshEpoch} onTotalCountChange={setLayerCount} />
        ) : (
          <OfflineDictionaryPanel onReconnect={() => void refreshCounts()} />
        )}
      </section>

      <section
        className="user-tab-panel"
        id="user-panel-frequency"
        role="tabpanel"
        aria-labelledby="user-tab-frequency"
        tabIndex={0}
        hidden={activeTab !== "frequency"}
      >
        {counts ? (
          <DictionaryLayerTable layer="frequency" totalCount={counts.frequency_count} refreshEpoch={refreshEpoch} onTotalCountChange={setLayerCount} />
        ) : (
          <OfflineDictionaryPanel onReconnect={() => void refreshCounts()} />
        )}
      </section>

      <section
        className="user-tab-panel"
        id="user-panel-overrides"
        role="tabpanel"
        aria-labelledby="user-tab-overrides"
        tabIndex={0}
        hidden={activeTab !== "overrides"}
      >
        <CandidateOverridePanel
          refreshEpoch={candidateRefreshEpoch}
          onTotalCountChange={setCandidateCount}
        />
      </section>

      {activeTab !== "overrides" && (
        <>
          <section className="callout">
            <span className="callout-icon"><LockOutlinedIcon fontSize="inherit" /></span>
            <div><strong>数据仅保存在本机</strong><p>词条存储在本机引擎数据库中；未提交的预编辑文本不会进入用户词典或日志。</p></div>
          </section>

          <section className="user-danger-zone" aria-labelledby="user-clear-heading">
            <div>
              <h2 id="user-clear-heading">清空用户词条</h2>
              <p id="user-clear-description">删除全部永久词条与智能调频记录；候选干预不受影响。此操作无法撤销。</p>
            </div>
            <button
              className="danger-button"
              id="user-clear"
              aria-describedby="user-clear-description"
              disabled={!counts || clearing}
              onClick={() => setConfirmingClear(true)}
            >
              清空永久词条与调频记录
            </button>
          </section>
        </>
      )}

      {confirmingClear ? (
        <ConfirmDialog
          titleId="clear-user-dictionary-title"
          title="清空永久词条与调频记录？"
          description={`将删除 ${counts?.permanent_count ?? 0} 条永久词条与 ${counts?.frequency_count ?? 0} 条调频记录；候选干预不会删除。此操作无法撤销。`}
          busy={clearing}
          onCancel={() => setConfirmingClear(false)}
          onConfirm={() => void clearUserDictionary()}
        />
      ) : null}
    </div>
  );
}

function OfflineDictionaryPanel({ onReconnect }: { onReconnect: () => void }) {
  return (
    <section className="panel empty-state" role="status">
      <div>引擎服务不可用，无法读取或管理用户词典。</div>
      <button className="text-button" onClick={onReconnect}>重新连接</button>
    </section>
  );
}

function DictionaryLayerTable({ layer, totalCount, refreshEpoch, onTotalCountChange }: {
  layer: UserDictionaryLayer;
  totalCount: number;
  refreshEpoch: number;
  onTotalCountChange: (layer: UserDictionaryLayer, totalCount: number) => void;
}) {
  const meta = LAYER_META[layer];
  const { showToast } = useSettings();
  const [pageIndex, setPageIndex] = useState(0);
  const [layerReload, setLayerReload] = useState(0);
  const [sort, setSort] = useState<UserDictionarySort>("frequency");
  const [search, setSearch] = useState("");
  const [appliedSearch, setAppliedSearch] = useState("");
  const [page, setPage] = useState<UserDictionaryPageData | null>(null);
  const [loading, setLoading] = useState(true);
  const [deleting, setDeleting] = useState(false);
  // A search narrows the page window, so pagination follows the filtered total
  // while the layer summary keeps the unfiltered count.
  const filteredTotal = page?.total_count ?? totalCount;
  const pageCount = Math.ceil(filteredTotal / MAX_USER_DICTIONARY_PAGE_SIZE);
  const maxPage = Math.max(0, pageCount - 1);
  const effectivePage = Math.min(pageIndex, maxPage);
  const { title } = meta;

  useEffect(() => {
    if (pageIndex > maxPage) setPageIndex(maxPage);
  }, [pageIndex, maxPage]);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setAppliedSearch(search);
      setPageIndex(0);
    }, SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [search]);

  useEffect(() => {
    let active = true;
    setLoading(true);
    void invokeSettings(
      "settings_get_user_dictionary_page",
      {
        layer,
        offset: effectivePage * MAX_USER_DICTIONARY_PAGE_SIZE,
        pageSize: MAX_USER_DICTIONARY_PAGE_SIZE,
        sort,
        search: appliedSearch,
      },
      (message) => showToast(message, "error"),
    ).then((result) => {
      if (!active) return;
      setPage(result ?? null);
      if (result && appliedSearch === "") onTotalCountChange(layer, result.total_count);
      setLoading(false);
    });
    return () => { active = false; };
  }, [layer, effectivePage, sort, appliedSearch, refreshEpoch, layerReload, onTotalCountChange, showToast]);

  const deleteEntry = async (code: string, text: string) => {
    if (deleting) return;
    setDeleting(true);
    try {
      const deleted = await invokeSettings(
        "settings_delete_user_entry",
        { layer, code, text },
        (message) => showToast(message, "error"),
      );
      if (!deleted) return;
      const nextTotal = Math.max(0, filteredTotal - 1);
      const nextMaxPage = Math.max(0, Math.ceil(nextTotal / MAX_USER_DICTIONARY_PAGE_SIZE) - 1);
      if (appliedSearch === "") onTotalCountChange(layer, nextTotal);
      if (pageIndex > nextMaxPage) setPageIndex(nextMaxPage);
      else setLayerReload((count) => count + 1);
      showToast("词条已删除");
    } finally {
      setDeleting(false);
    }
  };

  const body = loading
    ? <tr><td colSpan={4} className="empty-state">正在读取词条…</td></tr>
    : page === null
      ? <tr><td colSpan={4} className="empty-state">引擎服务不可用，无法读取这一层。</td></tr>
      : page.entries.length === 0
        ? <tr><td colSpan={4} className="empty-state">{appliedSearch === "" ? meta.emptyText : "没有匹配的词条"}</td></tr>
        : page.entries.map((entry) => (
          <tr key={`${entry.code}\0${entry.text}`}>
            <td><strong>{entry.text}</strong></td>
            <td><code>{entry.code}</code></td>
            <td>{entry.frequency ?? "—"}</td>
            <td>
              <button
                className="row-menu"
                title="删除词条"
                aria-label={`删除${title}词条 ${entry.text}`}
                disabled={deleting}
                onClick={() => void deleteEntry(entry.code, entry.text)}
              >
                <CloseOutlinedIcon fontSize="inherit" />
              </button>
            </td>
          </tr>
        ));

  return (
    <section className="panel table-panel user-data-table" aria-busy={loading || deleting}>
      <div className="table-toolbar">
        <div className="table-summary"><strong>{title}</strong></div>
        <span className="nav-count">{totalCount.toLocaleString()} 条</span>
        <div className="user-table-controls">
          <SettingsSelect
            width="compact"
            aria-label={`${title}排序方式`}
            value={sort}
            onChange={(event) => {
              if (isUserDictionarySort(event.target.value)) {
                setSort(event.target.value);
                setPageIndex(0);
              }
            }}
          >
            {SORT_OPTIONS.map((option) => (
              <option key={option.value} value={option.value}>{option.label}</option>
            ))}
          </SettingsSelect>
          <input
            className="user-table-search"
            type="search"
            aria-label={`搜索${title}词条`}
            placeholder="搜索词条或编码"
            value={search}
            onInput={(event) => setSearch(event.currentTarget.value)}
          />
        </div>
      </div>
      <div className="user-table-wrap">
        <table id={`user-table-${layer}`} aria-label={`${title}词条`}>
          <thead><tr><th scope="col">词条</th><th scope="col">编码</th><th scope="col">{meta.frequencyHeader}</th><th scope="col">操作</th></tr></thead>
          <tbody>
            {body}
          </tbody>
        </table>
      </div>
      <div className="table-toolbar table-footer">
        <span className="metric-muted">第 {pageCount ? effectivePage + 1 : 0} / {pageCount} 页</span>
        <div className="button-row">
          <button className="pager-button" aria-label={`上一页：${title}`} disabled={loading || effectivePage === 0 || !page} onClick={() => setPageIndex((current) => current - 1)}>
            <ArrowBackOutlinedIcon fontSize="small" />
          </button>
          <button className="pager-button" aria-label={`下一页：${title}`} disabled={loading || effectivePage + 1 >= pageCount || !page} onClick={() => setPageIndex((current) => current + 1)}>
            <ArrowForwardOutlinedIcon fontSize="small" />
          </button>
        </div>
      </div>
    </section>
  );
}
