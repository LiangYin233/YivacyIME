import { useState } from "react";
import { MAX_USER_DICTIONARY_PAGE_SIZE } from "../../runtimeContracts";
import CloseOutlinedIcon from "@mui/icons-material/CloseOutlined";
import { invokeSettings } from "../../ipc";
import { TableFooterPager } from "../components/TableFooterPager";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { useSettings } from "../store";
import type { CandidateOverrideKind, CandidateOverridePage } from "../../types";

const KIND_LABELS: Record<CandidateOverrideKind, string> = {
  blocked: "屏蔽",
  pinned: "置顶",
};

type CandidateOverridePanelProps = {
  active: boolean;
  page: CandidateOverridePage | null;
  pageIndex: number;
  loading: boolean;
  onPageChange: (pageIndex: number, mutated?: boolean) => void;
};

/** Stored candidate overrides and the switch that enables the candidate menu. */
export function CandidateOverridePanel({ active, page, pageIndex, loading, onPageChange }: CandidateOverridePanelProps) {
  const { settings, update, showToast } = useSettings();
  const [confirmingClear, setConfirmingClear] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [clearingEntry, setClearingEntry] = useState(false);
  if (!active) return null;
  const menuEnabled = settings.candidate_ui.candidate_menu_enabled;

  const totalCount = page?.total_count ?? 0;
  const pageCount = Math.ceil(totalCount / MAX_USER_DICTIONARY_PAGE_SIZE);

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
      const nextMaxPage = Math.max(0, Math.ceil(Math.max(0, totalCount - 1) / MAX_USER_DICTIONARY_PAGE_SIZE) - 1);
      onPageChange(Math.min(pageIndex, nextMaxPage), true);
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
      onPageChange(0, true);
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
            <button className="secondary-button" id="candidate-overrides-refresh" onClick={() => onPageChange(pageIndex)} disabled={loading || clearingEntry || clearing}>刷新</button>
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
        <TableFooterPager
          title="候选干预"
          pageIndex={pageIndex}
          pageCount={pageCount}
          disabled={loading || !page}
          setPageIndex={onPageChange}
        />
      </section>

      <section className="callout">
        <div><strong>干预作用于候选</strong><p>在候选窗口中把指针停在某个候选上约半秒即可打开操作菜单，可屏蔽、置顶、增减次数或删除用户词；这里列出全部已保存的干预项。</p></div>
      </section>

      <section className="user-danger-zone" aria-labelledby="overrides-clear-heading">
        <div>
          <h2 id="overrides-clear-heading">清空候选干预</h2>
          <p id="overrides-clear-description">删除全部屏蔽与置顶规则；永久词条、智能调频与上下文搭配不受影响。此操作无法撤销。</p>
        </div>
        <button
          className="danger-button"
          id="overrides-clear"
          aria-describedby="overrides-clear-description"
          disabled={loading || !page || totalCount === 0 || clearing || clearingEntry}
          onClick={() => setConfirmingClear(true)}
        >
          清空候选干预
        </button>
      </section>

      {confirmingClear ? (
        <ConfirmDialog
          titleId="clear-overrides-title"
          title="清空全部候选干预？"
          description={`将删除全部 ${totalCount} 条候选干预（屏蔽与置顶规则）；永久词条、智能调频与上下文搭配不受影响。此操作无法撤销。`}
          busy={clearing}
          onCancel={() => setConfirmingClear(false)}
          onConfirm={() => void clearAll()}
        />
      ) : null}
    </>
  );
}
