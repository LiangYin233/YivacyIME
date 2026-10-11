import { useEffect, useState } from "react";
import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import CheckCircleOutlinedIcon from "@mui/icons-material/CheckCircleOutlined";
import MemoryOutlinedIcon from "@mui/icons-material/MemoryOutlined";
import MenuBookOutlinedIcon from "@mui/icons-material/MenuBookOutlined";
import RefreshOutlinedIcon from "@mui/icons-material/RefreshOutlined";
import { statusLabel } from "../format";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";

export function OverviewPage() {
  const { settings, update, refresh, setActiveSection, showToast } = useSettings();
  const [shortcut, setShortcut] = useState(settings.shortcut);

  useEffect(() => setShortcut(settings.shortcut), [settings.shortcut]);

  const saveShortcut = () => {
    const value = shortcut.trim();
    if (!value) {
      showToast("快捷键不能为空", "error");
      return;
    }
    void update("settings_set_shortcut", { shortcut: value }, (draft) => { draft.shortcut = value; }, "快捷键已保存");
  };

  return (
    <div className="overview-layout">
      <div className="page-stack overview-primary">
        <section className="panel settings-card">
          <div className="panel-heading">
            <div><span className="section-kicker">KEYBOARD</span><h2>快捷键</h2></div>
            <span className="panel-meta">全局</span>
          </div>
          <div className="setting-surface">
            <div className="mode-row">
              <div><strong>切换输入法</strong><small>快捷键由 Windows 输入服务接管，冲突时以系统设置为准。</small></div>
              <div className="shortcut-editor"><input id="shortcut-input" value={shortcut} aria-label="切换输入法快捷键" onChange={(event) => setShortcut(event.target.value)} /><button className="secondary-button" id="shortcut-save" onClick={saveShortcut}>保存</button></div>
            </div>
          </div>
        </section>
        <section className="panel settings-card">
          <div className="panel-heading">
            <div><span className="section-kicker">LEARNING</span><h2>个性化学习</h2></div>
            <Toggle id="learning-toggle" checked={settings.learning_enabled} onChange={(enabled) => void update("settings_set_learning", { enabled }, (draft) => { draft.learning_enabled = enabled; }, enabled ? "个性化学习已开启" : "个性化学习已关闭")} />
          </div>
          <p className="panel-note">仅记录成功提交的候选，不保存未提交的组合串。</p>
          <div className="metric-line"><span>用户词条</span><strong>{settings.user_entries.length}</strong><span className="metric-muted">已启用</span></div>
        </section>
        <section className="panel status-panel">
          <div className="panel-heading">
            <div><span className="section-kicker">RUNTIME STATUS</span><h2>运行状态</h2></div>
            <button className="text-button" onClick={() => setActiveSection("system")}>查看全部状态 <ArrowForwardOutlinedIcon fontSize="inherit" /></button>
          </div>
          <div className="status-grid">
            <div className="status-item"><span className="status-icon blue"><MemoryOutlinedIcon fontSize="inherit" /></span><div><span>算法引擎</span><strong>{statusLabel(settings.engine_status)}</strong></div></div>
            <div className="status-item"><span className="status-icon green"><CheckCircleOutlinedIcon fontSize="inherit" /></span><div><span>TSF 注册</span><strong>{statusLabel(settings.tsf_status)}</strong></div></div>
            <div className="status-item"><span className="status-icon amber"><MenuBookOutlinedIcon fontSize="inherit" /></span><div><span>当前词库</span><strong>{settings.active_pack}</strong></div></div>
          </div>
        </section>
      </div>
      <aside className="overview-rail">
        <section className="rail-panel"><div className="rail-heading"><strong>隐私边界</strong><span>本机处理</span></div><p className="rail-copy">Yivacy 不联网。输入内容只在当前会话内存中处理，学习数据保存在本机用户目录。</p><button className="text-button" onClick={() => setActiveSection("system")}>管理数据 <ArrowForwardOutlinedIcon fontSize="inherit" /></button></section>
        <section className="rail-panel"><div className="rail-heading"><strong>当前方案</strong><span>{settings.profile_id}</span></div><div className="rail-detail"><span>已安装词库</span><strong>{settings.dictionaries.length}</strong></div><div className="rail-detail"><span>用户词条</span><strong>{settings.user_entries.length}</strong></div></section>
        <button className="sync-callout" onClick={() => void refresh()}><span><RefreshOutlinedIcon fontSize="inherit" /></span><div><strong>刷新设置状态</strong><small>从本地设置服务重新读取当前状态</small></div><b><ArrowForwardOutlinedIcon fontSize="inherit" /></b></button>
      </aside>
    </div>
  );
}
