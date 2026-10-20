import { useEffect, useState } from "react";
import ArrowBackOutlinedIcon from "@mui/icons-material/ArrowBackOutlined";
import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import CloseOutlinedIcon from "@mui/icons-material/CloseOutlined";
import LockOutlinedIcon from "@mui/icons-material/LockOutlined";
import { USER_DICTIONARY_PAGE_SIZE, useSettings } from "../store";
import type { UserDictionaryLayer, UserDictionaryPage as UserDictionaryPageData } from "../../types";

export function UserPage() {
  const { settings, clearUserDictionary, exportUserData, refresh } = useSettings();
  const counts = settings.user_dictionary_counts;

  useEffect(() => { void refresh(); }, [refresh]);

  return (
    <div className="page-stack">
      <section className="section-band compact-band">
        <div className="section-copy"><h2>用户词典</h2><p>永久层保存分段合并后的最终稿；调频层记录提交频次并参与上下文排序。</p></div>
        <div className="button-row user-dictionary-actions">
          <button className="primary-button" id="user-export" disabled={!counts} onClick={() => void exportUserData()}>导出所有</button>
          <button className="text-danger" id="user-clear" disabled={!counts} onClick={() => void clearUserDictionary()}>清空所有</button>
        </div>
      </section>

      {counts ? (
        <>
          <DictionaryLayerTable layer="permanent" totalCount={counts.permanent_count} />
          <DictionaryLayerTable layer="frequency" totalCount={counts.frequency_count} />
        </>
      ) : (
        <section className="panel empty-state" role="status">
          <div>引擎服务不可用，无法读取或管理用户词典。</div>
          <button className="text-button" onClick={() => void refresh()}>重新连接</button>
        </section>
      )}

      <section className="callout">
        <span className="callout-icon"><LockOutlinedIcon fontSize="inherit" /></span>
        <div><strong>数据仅保存在本机</strong><p>词条存储在本机引擎数据库中；未提交的预编辑文本不会进入用户词典或日志。</p></div>
      </section>
    </div>
  );
}

function DictionaryLayerTable({ layer, totalCount }: { layer: UserDictionaryLayer; totalCount: number }) {
  const { getUserDictionaryPage, deleteUserDictionaryEntry, showToast } = useSettings();
  const [pageIndex, setPageIndex] = useState(0);
  const [page, setPage] = useState<UserDictionaryPageData | null>(null);
  const [loading, setLoading] = useState(true);
  const pageCount = Math.ceil(totalCount / USER_DICTIONARY_PAGE_SIZE);
  const title = layer === "permanent" ? "永久层" : "调频层";
  const description = layer === "permanent" ? "分段合并后最终上屏的词条，不衰减。" : "沿用现有频次、上下文与衰减逻辑。";

  useEffect(() => {
    if (pageIndex >= pageCount && pageCount > 0) {
      setPageIndex(pageCount - 1);
      return;
    }
    let active = true;
    setLoading(true);
    void getUserDictionaryPage(layer, pageIndex * USER_DICTIONARY_PAGE_SIZE).then((result) => {
      if (!active) return;
      setPage(result);
      setLoading(false);
    });
    return () => { active = false; };
  }, [getUserDictionaryPage, layer, pageCount, pageIndex, totalCount]);

  const deleteEntry = async (code: string, text: string) => {
    const deleted = await deleteUserDictionaryEntry(layer, code, text);
    if (!deleted) return;
    showToast("词条已删除");
  };

  return (
    <section className="panel table-panel">
      <div className="table-toolbar">
        <div className="table-summary"><strong>{title}</strong><span>{description}</span></div>
        <span className="nav-count">{totalCount.toLocaleString()} 条</span>
      </div>
      <div className="user-table-wrap">
        <table aria-label={`${title}词条`}>
          <thead><tr><th>词条</th><th>编码</th><th>{layer === "permanent" ? "频次" : "使用次数"}</th><th></th></tr></thead>
          <tbody>
            {loading ? (
              <tr><td colSpan={4} className="empty-state">正在读取词条…</td></tr>
            ) : page === null ? (
              <tr><td colSpan={4} className="empty-state">引擎服务不可用，无法读取这一层。</td></tr>
            ) : page.entries.length === 0 ? (
              <tr><td colSpan={4} className="empty-state">{layer === "permanent" ? "暂无永久词条" : "暂无调频记录"}</td></tr>
            ) : (
              page.entries.map((entry) => (
                <tr key={`${entry.code}\0${entry.text}`}>
                  <td><strong>{entry.text}</strong></td>
                  <td><code>{entry.code}</code></td>
                  <td>{entry.frequency ?? "—"}</td>
                  <td>
                    <button
                      className="row-menu"
                      title="删除词条"
                      aria-label={`删除${title}词条 ${entry.text}`}
                      onClick={() => void deleteEntry(entry.code, entry.text)}
                    >
                      <CloseOutlinedIcon fontSize="inherit" />
                    </button>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
      <div className="table-toolbar">
        <span className="metric-muted">第 {pageCount ? pageIndex + 1 : 0} / {pageCount} 页</span>
        <div className="button-row">
          <button className="text-button" aria-label={`上一页：${title}`} disabled={loading || pageIndex === 0 || !page} onClick={() => setPageIndex((current) => current - 1)}>
            <ArrowBackOutlinedIcon fontSize="small" />
          </button>
          <button className="text-button" aria-label={`下一页：${title}`} disabled={loading || pageIndex + 1 >= pageCount || !page} onClick={() => setPageIndex((current) => current + 1)}>
            <ArrowForwardOutlinedIcon fontSize="small" />
          </button>
        </div>
      </div>
    </section>
  );
}
