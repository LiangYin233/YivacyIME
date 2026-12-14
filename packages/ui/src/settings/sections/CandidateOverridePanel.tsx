import { useCallback, useEffect, useState } from "react";
import ArrowBackOutlinedIcon from "@mui/icons-material/ArrowBackOutlined";
import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import CloseOutlinedIcon from "@mui/icons-material/CloseOutlined";
import { invokeSettings } from "../../ipc";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { useSettings } from "../store";
import type { CandidateOverrideKind, CandidateOverridePage } from "../../types";

const OVERRIDE_PAGE_SIZE = 8;

const KIND_LABELS: Record<CandidateOverrideKind, string> = {
  blocked: "屏蔽",
  pinned: "置顶",
};

type CandidateOverridePanelProps = {
  refreshEpoch?: number;
  onTotalCountChange?: (count: number | null) => void;
};

/** Stored candidate overrides and the switch that enables the candidate menu. */
export function CandidateOverridePanel({ refreshEpoch = 0, onTotalCountChange }: CandidateOverridePanelProps) {
  const { settings, update, engineGeneration, showToast } = useSettings();
  const [pageIndex, setPageIndex] = useState(0);
  const [page, setPage] = useState<CandidateOverridePage | null>(null);
  const [loading, setLoading] = useState(true);
  const [reload, setReload] = useState(0);
  const [confirmingClear, setConfirmingClear] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [clearingEntry, setClearingEntry] = useState(false);
  const menuEnabled = settings.candidate_ui.candidate_menu_enabled;

  const totalCount = page?.total_count ?? 0;
  const pageCount = Math.ceil(totalCount / OVERRIDE_PAGE_SIZE);
  const maxPage = Math.max(0, pageCount - 1);
  const effectivePage = Math.min(pageIndex, maxPage);

  useEffect(() => {
    if (pageIndex > maxPage) setPageIndex(maxPage);
  }, [pageIndex, maxPage]);

  useEffect(() => {
    let active = true;
    setLoading(true);
    void invokeSettings(
      "settings_get_candidate_override_page",
      { offset: effectivePage * OVERRIDE_PAGE_SIZE, pageSize: OVERRIDE_PAGE_SIZE },
      (message) => showToast(message, "error"),
    ).then((result) => {
      if (!active) return;
      setPage(result ?? null);
      onTotalCountChange?.(result?.total_count ?? null);
      setLoading(false);
    });
    return () => { active = false; };
  }, [effectivePage, reload, refreshEpoch, engineGeneration, onTotalCountChange, showToast]);

  const refresh = useCallback(() => setReload((count) => count + 1), []);

  const clearOverride = async (code: string, text: string) => {
    if (clearingEntry || clearing) return;
    setClearingEntry(true);
    try {
      const cleared = await invokeSettings(
        "settings_clear_candidate_override",
        { code, text },
        (message) => showToast(message, "error"),
      );
      if (!cleared) return;
      const nextMaxPage = Math.max(0, Math.ceil(Math.max(0, totalCount - 1) / OVERRIDE_PAGE_SIZE) - 1);
      if (pageIndex > nextMaxPage) setPageIndex(nextMaxPage);
      else refresh();
      showToast("已解除");
    } finally {
      setClearingEntry(false);
    }
  };

  const clearAll = async () => {
    if (clearing) return;
    setClearing(true);
    try {
      const cleared = await invokeSettings(
        "settings_clear_all_candidate_overrides",
        undefined,
        (message) => showToast(message, "error"),
      );
      if (!cleared) return;
      setPageIndex(0);
      refresh();
      setConfirmingClear(false);
      showToast("候选干预已清空");
    } finally {
      setClearing(false);
    }
  };

  const body = loading
    ? <tr><td colSpan={4} className="empty-state">正在读取干预项…</td></tr>
    : page === null
      ? <tr><td colSpan={4} className="empty-state">引擎服务不可用，无法读取干预项。</td></tr>
      : page.entries.length === 0
        ? <tr><td colSpan={4} className="empty-state">暂无候选干预</td></tr>
        : page.entries.map((entry) => (
          <tr key={`${entry.code}\0${entry.text}`}>
            <td>{KIND_LABELS[entry.kind]}</td>
            <td><strong>{entry.text}</strong></td>
            <td><code>{entry.code}</code></td>
            <td>
              <button
                className="row-menu"
                title="解除"
                aria-label={`解除 ${entry.text} 的${KIND_LABELS[entry.kind]}`}
                disabled={clearingEntry || clearing}
                onClick={() => void clearOverride(entry.code, entry.text)}
              >
                <CloseOutlinedIcon fontSize="inherit" />
              </button>
            </td>
          </tr>
        ));

  return (
    <>
      <section className="panel table-panel user-data-table user-data-table--overrides" aria-busy={loading || clearingEntry}>
        <div className="table-toolbar">
          <div className="table-summary">
            <strong>候选干预</strong>
            <span className="nav-count">{totalCount.toLocaleString()} 条</span>
          </div>
          <div className="user-override-controls">
            <label className="checkbox-pill" htmlFor="candidate-menu-enabled">
              <input
                id="candidate-menu-enabled"
                type="checkbox"
                checked={menuEnabled}
                onChange={(event) => {
                  const candidate_ui = {
                    ...settings.candidate_ui,
                    candidate_menu_enabled: event.currentTarget.checked,
                  };
                  void update(
                    { type: "candidate_ui", config: candidate_ui },
                    event.currentTarget.checked ? "候选操作菜单已启用" : "候选操作菜单已停用",
                  );
                }}
              />
              <span>启用候选操作菜单</span>
            </label>
            <button className="secondary-button" id="candidate-overrides-refresh" onClick={refresh} disabled={loading || clearingEntry || clearing}>刷新</button>
          </div>
        </div>
        <div className="user-table-wrap">
          <table aria-label="候选干预项">
            <thead><tr><th scope="col">类型</th><th scope="col">词条</th><th scope="col">编码</th><th scope="col">操作</th></tr></thead>
            <tbody>
              {body}
            </tbody>
          </table>
        </div>
        <div className="table-toolbar table-footer">
          <span className="metric-muted">第 {pageCount ? effectivePage + 1 : 0} / {pageCount} 页</span>
          <div className="button-row">
            <button className="pager-button" aria-label="上一页：候选干预" disabled={loading || effectivePage === 0 || !page} onClick={() => setPageIndex((current) => current - 1)}>
              <ArrowBackOutlinedIcon fontSize="small" />
            </button>
            <button className="pager-button" aria-label="下一页：候选干预" disabled={loading || effectivePage + 1 >= pageCount || !page} onClick={() => setPageIndex((current) => current + 1)}>
              <ArrowForwardOutlinedIcon fontSize="small" />
            </button>
          </div>
        </div>
      </section>

      <section className="callout">
        <div><strong>干预作用于候选</strong><p>在候选窗口中把指针停在某个候选上约半秒即可打开操作菜单，可屏蔽、置顶、增减次数或删除用户词；这里列出全部已保存的干预项。</p></div>
      </section>

      <section className="user-danger-zone" aria-labelledby="overrides-clear-heading">
        <div>
          <h2 id="overrides-clear-heading">清空候选干预</h2>
          <p id="overrides-clear-description">删除全部屏蔽与置顶规则；永久词条和智能调频记录不受影响。此操作无法撤销。</p>
        </div>
        <button
          className="danger-button"
          id="overrides-clear"
          aria-describedby="overrides-clear-description"
          disabled={!page || totalCount === 0 || clearing || clearingEntry}
          onClick={() => setConfirmingClear(true)}
        >
          清空候选干预
        </button>
      </section>

      {confirmingClear ? (
        <ConfirmDialog
          titleId="clear-overrides-title"
          title="清空全部候选干预？"
          description={`将删除全部 ${totalCount} 条候选干预（屏蔽与置顶规则）；永久词条和智能调频记录不会删除。此操作无法撤销。`}
          busy={clearing}
          onCancel={() => setConfirmingClear(false)}
          onConfirm={() => void clearAll()}
        />
      ) : null}
    </>
  );
}
