import { useSettings } from "../store";

export function UserPage() {
  const { settings, update, clearUserData, exportUserData, showToast } = useSettings();
  const entries = settings.user_entries;

  return (
    <div className="page-stack">
      <section className="section-band compact-band">
        <div className="section-copy"><span className="section-kicker">LOCAL LEARNING</span><h2>用户词条</h2><p>这些数据只来自你主动提交的候选，可随时导出、删除或清空。</p></div>
        <div className="button-row">
          <button className="secondary-button" id="user-import" onClick={() => showToast("请通过后端设置服务导入版本化 JSON", "error")}>导入</button>
          <button className="primary-button" id="user-export" onClick={() => void exportUserData()}>导出数据</button>
        </div>
      </section>
      <section className="stats-strip">
        <div><span>词条总数</span><strong>{entries.length}</strong></div>
        <div><span>本周新增</span><strong>12</strong></div>
        <div><span>数据空间</span><strong>{entries.length ? "48 KB" : "0 KB"}</strong></div>
      </section>
      <section className="panel table-panel">
        <div className="table-toolbar">
          <div className="table-summary"><strong>最近使用</strong><span>按提交次数排序</span></div>
          <button className="text-danger" id="user-clear" onClick={() => void clearUserData()}>清空用户词条</button>
        </div>
        <div className="user-table-wrap">
          <table>
            <thead><tr><th>词条</th><th>编码</th><th>使用次数</th><th>最近使用</th><th></th></tr></thead>
            <tbody>
              {entries.length === 0 ? (
                <tr><td colSpan={5} className="empty-state">还没有学习词条</td></tr>
              ) : (
                entries.map((entry) => (
                  <tr key={entry.id}>
                    <td><strong>{entry.text}</strong></td>
                    <td><code>{entry.code}</code></td>
                    <td>{entry.frequency}</td>
                    <td>{entry.updated}</td>
                    <td>
                      <button
                        className="row-menu"
                        title="删除词条"
                        aria-label="删除词条"
                        onClick={() => void update("settings_delete_user_entry", { id: entry.id }, (draft) => {
                          draft.user_entries = draft.user_entries.filter((item) => item.id !== entry.id);
                        }, "词条已删除")}
                      >
                        ×
                      </button>
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </section>
      <div className="privacy-note"><span className="lock-icon">⌑</span><span>未提交的预编辑文本不会进入用户词典、日志或诊断报告。</span></div>
    </div>
  );
}
