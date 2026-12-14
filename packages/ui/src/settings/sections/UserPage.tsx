import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from "react";
import { open as openFileDialog, save as saveFileDialog } from "@tauri-apps/plugin-dialog";
import CloseOutlinedIcon from "@mui/icons-material/CloseOutlined";
import LockOutlinedIcon from "@mui/icons-material/LockOutlined";
import { hasTauri, invokeSettings } from "../../ipc";
import { TableFooterPager } from "../components/TableFooterPager";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { SettingsSelect } from "../components/SettingsSelect";
import { CandidateOverridePanel } from "./CandidateOverridePanel";
import { MAX_USER_DICTIONARY_PAGE_SIZE } from "../../runtimeContracts";
import { useSettings } from "../store";
import type {
  UserDictionaryCounts, UserDictionaryLayer, UserDictionaryPage as UserDictionaryPageData,
  UserDictionarySort, UserContextBigramPage, UserContextBigramRow, UserDictionaryEntry,
} from "../../types";

const SORT_OPTIONS: { value: UserDictionarySort; label: string }[] = [
  { value: "frequency", label: "调频顺序" },
  { value: "insertion", label: "加入顺序" },
  { value: "alphabetical", label: "字母顺序" },
];

const SEARCH_DEBOUNCE_MS = 200;

const DATA_TABS = [
  { id: "permanent", label: "永久词条" },
  { id: "frequency", label: "智能调频" },
  { id: "bigram", label: "上下文搭配" },
] as const;
const USER_TABS = [...DATA_TABS, { id: "overrides", label: "候选干预" }] as const;
type UserTabId = typeof USER_TABS[number]["id"];
type DataLayer = UserDictionaryLayer | "bigram";

function isUserDictionarySort(value: string): value is UserDictionarySort {
  return SORT_OPTIONS.some((option) => option.value === value);
}

const LAYER_META: Record<DataLayer, {
  unaffected: string;
  countKey: keyof UserDictionaryCounts;
  title: string;
  frequencyHeader: string;
  emptyText: string;
}> = {
  permanent: {
    unaffected: "智能调频、上下文搭配与候选干预",
    countKey: "permanent_count",
    title: "用户词典记忆",
    frequencyHeader: "频次",
    emptyText: "暂无永久词条",
  },
  frequency: {
    unaffected: "永久词条、上下文搭配与候选干预",
    countKey: "frequency_count",
    title: "智能调频记忆",
    frequencyHeader: "使用次数",
    emptyText: "暂无调频记录",
  },
  bigram: {
    unaffected: "永久词条、智能调频与候选干预",
    countKey: "bigram_count",
    title: "上下文搭配",
    frequencyHeader: "频次",
    emptyText: "暂无上下文搭配",
  },
};

export function UserPage() {
  const { engineGeneration, runUserDataRestore, showToast } = useSettings();
  const [counts, setCounts] = useState<UserDictionaryCounts | null>(null);
  const [candidateCount, setCandidateCount] = useState<number | null>(null);
  const [refreshEpoch, setRefreshEpoch] = useState(0);
  const [activeTab, setActiveTab] = useState<UserTabId>("permanent");
  const [refreshing, setRefreshing] = useState(false);
  const countsRequestGeneration = useRef(0);
  const tabRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const refreshCounts = useCallback(async (reloadPages = true) => {
    const requestGeneration = countsRequestGeneration.current + 1;
    countsRequestGeneration.current = requestGeneration;
    const remote = await invokeSettings(
      "settings_get_user_dictionary_counts",
      undefined,
      (message) => {
        if (requestGeneration === countsRequestGeneration.current) showToast(message, "error");
      },
    );
    if (requestGeneration === countsRequestGeneration.current) {
      setCounts(remote ?? null);
      if (reloadPages) setRefreshEpoch((epoch) => epoch + 1);
    }
    return remote != null;
  }, [showToast]);

  useEffect(() => { void refreshCounts(); }, [refreshCounts, engineGeneration]);

  const setLayerCount = useCallback((layer: DataLayer, totalCount: number) => {
    const key = LAYER_META[layer].countKey;
    setCounts((current) => current && current[key] !== totalCount ? { ...current, [key]: totalCount } : current);
  }, []);

  const refreshData = async () => {
    if (refreshing) return false;
    setRefreshing(true);
    try {
      return await refreshCounts();
    } finally {
      setRefreshing(false);
    }
  };

  const requireDesktop = (action: string) => {
    if (hasTauri) return true;
    showToast(`请在桌面应用中${action}`, "error");
    return false;
  };

  const restoreUserData = async () => {
    if (!requireDesktop("恢复用户数据")) return;
    try {
      const path = await openFileDialog({
        title: "恢复用户数据",
        filters: [{ name: "JSON 文件", extensions: ["json"] }],
      });
      if (typeof path !== "string") return;
      await runUserDataRestore(async () => {
        const report = await invokeSettings("settings_import_user_data", { path }, (message) => showToast(message, "error"));
        if (!report) return;
        const refreshed = await refreshData();
        const groups = [report.permanent, report.frequency, report.context_bigrams, report.overrides];
        const added = groups.reduce((sum, group) => sum + group.added, 0);
        const updated = groups.reduce((sum, group) => sum + group.updated, 0);
        const summary = `用户数据已合并，新增 ${added} 条，更新 ${updated} 条`;
        if (refreshed) showToast(summary);
        else showToast(`${summary}。刷新失败，请重新连接`, "error");
      });
    } catch (error) {
      showToast(`无法恢复用户数据：${String(error)}`, "error");
    }
  };

  const exportUserData = async () => {
    if (!requireDesktop("备份用户数据")) return;
    try {
      const path = await saveFileDialog({
        title: "备份用户数据",
        defaultPath: "yivacy-user-data.json",
        filters: [{ name: "JSON 文件", extensions: ["json"] }],
      });
      if (!path) return;
      const exported = await invokeSettings(
        "settings_export_user_data",
        { path },
        (message) => showToast(message, "error"),
      );
      if (exported) showToast("用户数据已备份");
    } catch (error) {
      showToast(`无法备份用户数据：${String(error)}`, "error");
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
    bigram: counts?.bigram_count ?? null,
    overrides: candidateCount,
  };

  return (
    <div className="page-stack user-page">
      <section className="section-band compact-band user-dictionary-band" aria-label="用户数据常用操作">
        <div className="button-row user-dictionary-actions">
          <button className="primary-button" id="user-export" disabled={!counts} onClick={() => void exportUserData()}>备份用户数据</button>
          <button className="secondary-button" id="user-restore" disabled={!counts || refreshing} onClick={() => void restoreUserData()}>恢复用户数据</button>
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

      {DATA_TABS.map(({ id, label }) => (
        <section
          key={id}
          className="user-tab-panel"
          id={`user-panel-${id}`}
          role="tabpanel"
          aria-labelledby={`user-tab-${id}`}
          tabIndex={0}
          hidden={activeTab !== id}
        >
          <DictionaryLayerTable
            layer={id}
            label={label}
            totalCount={counts?.[LAYER_META[id].countKey] ?? null}
            refreshEpoch={refreshEpoch}
            refreshCounts={refreshCounts}
            onTotalCountChange={setLayerCount}
          />
        </section>
      ))}

      <section
        className="user-tab-panel"
        id="user-panel-overrides"
        role="tabpanel"
        aria-labelledby="user-tab-overrides"
        tabIndex={0}
        hidden={activeTab !== "overrides"}
      >
        <CandidateOverridePanel
          offline={!counts}
          onReconnect={() => void refreshData()}
          refreshEpoch={refreshEpoch}
          onTotalCountChange={setCandidateCount}
        />
      </section>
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

function DictionaryLayerTable({ layer, label, totalCount, refreshEpoch, refreshCounts, onTotalCountChange }: {
  label: string;
  refreshCounts: (reloadPages?: boolean) => Promise<boolean>;
  layer: DataLayer;
  totalCount: number | null;
  refreshEpoch: number;
  onTotalCountChange: (layer: DataLayer, totalCount: number) => void;
}) {
  const meta = LAYER_META[layer];
  const { showToast } = useSettings();
  const [pageIndex, setPageIndex] = useState(0);
  const [layerReload, setLayerReload] = useState(0);
  const [sort, setSort] = useState<UserDictionarySort>("frequency");
  const [search, setSearch] = useState("");
  const [appliedSearch, setAppliedSearch] = useState("");
  const [page, setPage] = useState<UserDictionaryPageData | UserContextBigramPage | null>(null);
  const [loading, setLoading] = useState(true);
  const [deleting, setDeleting] = useState(false);
  const [confirmingClear, setConfirmingClear] = useState(false);
  const [clearing, setClearing] = useState(false);
  const offline = totalCount === null;
  const tableLabel = layer === "bigram" ? label : `${meta.title}词条`;
  const clearDescription = `仅删除全部${label}${layer === "permanent" ? "" : "记录"}。${meta.unaffected}不受影响。此操作无法撤销。`;
  // A search narrows the page window, so pagination follows the filtered total
  // while the layer summary keeps the unfiltered count.
  const filteredTotal = page?.total_count ?? totalCount ?? 0;
  const pageCount = Math.ceil(filteredTotal / MAX_USER_DICTIONARY_PAGE_SIZE);
  const maxPage = Math.max(0, pageCount - 1);
  const effectivePage = Math.min(pageIndex, maxPage);
  const { title } = meta;

  useEffect(() => {
    if (pageIndex > maxPage) setPageIndex(maxPage);
  }, [pageIndex, maxPage]);

  useEffect(() => {
    if (search === appliedSearch) return;
    const timer = window.setTimeout(() => {
      setAppliedSearch(search);
      setPageIndex(0);
    }, SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [search, appliedSearch]);

  useEffect(() => {
    if (offline) {
      setPage(null);
      setLoading(false);
      return;
    }
    let active = true;
    setLoading(true);
    const query = {
      offset: effectivePage * MAX_USER_DICTIONARY_PAGE_SIZE,
      pageSize: MAX_USER_DICTIONARY_PAGE_SIZE,
      sort,
      search: appliedSearch,
    };
    const onError = (message: string) => showToast(message, "error");
    const request = layer === "bigram"
      ? invokeSettings("settings_get_user_context_bigram_page", query, onError)
      : invokeSettings("settings_get_user_dictionary_page", { layer, ...query }, onError);
    void request.then((result) => {
      if (!active) return;
      setPage(result ?? null);
      if (result && appliedSearch === "") onTotalCountChange(layer, result.total_count);
      setLoading(false);
    });
    return () => { active = false; };
  }, [offline, layer, effectivePage, sort, appliedSearch, refreshEpoch, layerReload, onTotalCountChange, showToast]);

  const clearLayer = async () => {
    setClearing(true);
    try {
      const cleared = await invokeSettings(
        "settings_clear_user_dictionary",
        { scope: layer === "bigram" ? "context_bigram" : layer },
        (message) => showToast(message, "error"),
      );
      if (!cleared) return;
      setPageIndex(0);
      setLayerReload((count) => count + 1);
      const refreshed = await refreshCounts(false);
      setConfirmingClear(false);
      if (refreshed) showToast(`${label}已清空`);
      else showToast(`${label}已清空。刷新失败，请重新连接`, "error");
    } finally {
      setClearing(false);
    }
  };

  const deleteEntry = async (entry: UserDictionaryEntry | UserContextBigramRow) => {
    if (deleting) return;
    setDeleting(true);
    try {
      const onError = (message: string) => showToast(message, "error");
      let deleted;
      if (layer === "bigram" && "previous_word" in entry) {
        deleted = await invokeSettings("settings_delete_user_context_bigram", {
          previousWord: entry.previous_word, nextWord: entry.next_word,
        }, onError);
      } else if (layer !== "bigram" && "code" in entry) {
        deleted = await invokeSettings("settings_delete_user_entry", { layer, code: entry.code, text: entry.text }, onError);
      }
      if (!deleted) return;
      const nextTotal = Math.max(0, filteredTotal - 1);
      const nextMaxPage = Math.max(0, Math.ceil(nextTotal / MAX_USER_DICTIONARY_PAGE_SIZE) - 1);
      if (pageIndex > nextMaxPage) setPageIndex(nextMaxPage);
      else setLayerReload((count) => count + 1);
      showToast(layer === "bigram" ? "上下文搭配已删除" : "词条已删除");
      if (appliedSearch !== "") await refreshCounts(false);
    } finally {
      setDeleting(false);
    }
  };

  const body = loading
    ? <tr><td colSpan={4} className="empty-state">正在读取数据…</td></tr>
    : page === null
      ? <tr><td colSpan={4} className="empty-state">引擎服务不可用，无法读取这一层。</td></tr>
      : page.entries.length === 0
        ? <tr><td colSpan={4} className="empty-state">{appliedSearch === "" ? meta.emptyText : "没有匹配的记录"}</td></tr>
        : page.entries.map((entry) => {
          const pair = "previous_word" in entry;
          const first = pair ? entry.previous_word : entry.text;
          const second = pair ? entry.next_word : entry.code;
          return (
            <tr key={`${first}\0${second}`}>
              <td>
                <strong>{first}</strong>
                {layer === "permanent" && !pair && entry.probation && <span className="user-probation">试用</span>}
              </td>
              <td>{pair ? second : <code>{second}</code>}</td>
              <td>{entry.frequency ?? "—"}</td>
              <td>
                <button
                  className="row-menu"
                  title={pair ? "删除上下文搭配" : "删除词条"}
                  aria-label={`删除${tableLabel} ${first}${pair ? ` → ${second}` : ""}`}
                  disabled={deleting || clearing}
                  onClick={() => void deleteEntry(entry)}
                >
                  <CloseOutlinedIcon fontSize="inherit" />
                </button>
              </td>
            </tr>
          );
        });

  return (
    <>
      {offline ? <OfflineDictionaryPanel onReconnect={() => void refreshCounts()} /> : (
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
                aria-label={`搜索${tableLabel}`}
                placeholder={layer === "bigram" ? "搜索前词或后词" : "搜索词条或编码"}
                value={search}
                onInput={(event) => setSearch(event.currentTarget.value)}
              />
            </div>
          </div>
          <div className="user-table-wrap">
            <table id={`user-table-${layer}`} aria-label={tableLabel}>
              <thead>
                <tr>
                  <th scope="col">{layer === "bigram" ? "前词" : "词条"}</th>
                  <th scope="col">{layer === "bigram" ? "后词" : "编码"}</th>
                  <th scope="col">{meta.frequencyHeader}</th>
                  <th scope="col">操作</th>
                </tr>
              </thead>
              <tbody>
                {body}
              </tbody>
            </table>
          </div>
          <TableFooterPager
            title={title}
            pageIndex={effectivePage}
            pageCount={pageCount}
            disabled={loading || !page}
            setPageIndex={setPageIndex}
          />
        </section>
      )}
      <section className="callout">
        <span className="callout-icon"><LockOutlinedIcon fontSize="inherit" /></span>
        <div><strong>数据仅保存在本机</strong><p>词条存储在本机引擎数据库中。未提交的预编辑文本不会进入用户词典或日志。</p></div>
      </section>
      <section className="user-danger-zone" aria-labelledby={`clear-${layer}-heading`}>
        <div>
          <h2 id={`clear-${layer}-heading`}>清空{label}</h2>
          <p id={`clear-${layer}-description`}>{clearDescription}</p>
        </div>
        <button
          className="danger-button"
          id={`clear-${layer}`}
          aria-describedby={`clear-${layer}-description`}
          disabled={!totalCount || !page || loading || clearing || deleting}
          onClick={() => setConfirmingClear(true)}
        >
          清空{label}
        </button>
      </section>
      {confirmingClear && (
        <ConfirmDialog
          titleId={`clear-${layer}-title`}
          title={`清空${label}（${totalCount?.toLocaleString() ?? 0} 条）？`}
          description={clearDescription}
          busy={clearing}
          onCancel={() => setConfirmingClear(false)}
          onConfirm={() => void clearLayer()}
        />
      )}
    </>
  );
}
