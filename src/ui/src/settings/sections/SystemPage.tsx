import ApiOutlinedIcon from "@mui/icons-material/ApiOutlined";
import CheckCircleOutlinedIcon from "@mui/icons-material/CheckCircleOutlined";
import ContentCopyOutlinedIcon from "@mui/icons-material/ContentCopyOutlined";
import DownloadOutlinedIcon from "@mui/icons-material/DownloadOutlined";
import { statusLabel } from "../format";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";

export function SystemPage() {
  const { settings, update, refresh, applyRuntime, applyingRuntime, clearUserData, exportDiagnostics, showToast } = useSettings();

  return (
    <div className="page-stack">
      <section className="content-grid two-columns">
        <div className="panel">
          <div className="panel-heading"><div><h2>数据与隐私</h2></div></div>
          <div className="setting-list">
            <div className="setting-line">
              <span><strong>启用个性化学习</strong><small>只记录成功提交的候选</small></span>
              <Toggle id="system-learning-toggle" checked={settings.learning_enabled} onChange={(enabled) => void update("settings_set_learning", { enabled }, (draft) => { draft.learning_enabled = enabled; }, enabled ? "个性化学习已开启" : "个性化学习已关闭")} />
            </div>
            <div className="setting-line">
              <span><strong>数据目录</strong><small>{settings.data_dir}</small></span>
              <button className="row-menu" title="复制数据目录" aria-label="复制数据目录" onClick={() => void navigator.clipboard?.writeText(settings.data_dir).then(() => showToast("数据目录已复制"))}><ContentCopyOutlinedIcon fontSize="inherit" /></button>
            </div>
            <label className="setting-line">
              <span><strong>日志级别</strong><small>日志不含输入原文</small></span>
              <select id="log-level" value={settings.log_level} onChange={(event) => {
                const level = event.target.value;
                void update("settings_set_log_level", { level }, (draft) => { draft.log_level = level; }, "日志级别已更新");
              }}>
                <option value="error">仅错误</option>
                <option value="warn">警告</option>
                <option value="info">信息</option>
              </select>
            </label>
          </div>
        </div>
        <div className="panel">
          <div className="panel-heading"><div><h2>诊断报告</h2></div></div>
          <p className="panel-note">导出的报告只包含版本、状态和错误码，不包含输入内容。</p>
          <button className="primary-button full-button" id="apply-runtime" disabled={applyingRuntime} onClick={() => void applyRuntime()}>{applyingRuntime ? "正在应用…" : "应用配置"}</button>
          <button className="secondary-button full-button" id="diagnostics-export" onClick={exportDiagnostics}>导出诊断报告 <DownloadOutlinedIcon fontSize="inherit" /></button>
        </div>
      </section>
      <section className="panel status-panel">
        <div className="panel-heading"><div><h2>安装状态</h2></div></div>
        <div className="install-grid">
          <div className="install-item"><span className="status-icon green"><CheckCircleOutlinedIcon fontSize="inherit" /></span><div><span>当前 pack</span><strong>{settings.active_pack}</strong><small>已校验</small></div></div>
          <div className="install-item"><span className="status-icon green"><CheckCircleOutlinedIcon fontSize="inherit" /></span><div><span>Windows TSF</span><strong>{statusLabel(settings.tsf_status)}</strong><small>配置已生效</small></div></div>
          <div className="install-item"><span className="status-icon blue"><ApiOutlinedIcon fontSize="inherit" /></span><div><span>协议版本</span><strong>Settings v1</strong><small>候选 v2 · 引擎 v2</small></div></div>
        </div>
      </section>
      <section className="danger-zone">
        <div><h2>重置用户数据</h2><p>删除当前方案的学习词条，操作前建议先导出备份。</p></div>
        <button className="danger-button" onClick={() => void clearUserData()}>重置数据</button>
      </section>
    </div>
  );
}
