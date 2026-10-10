import { useEffect } from "react";
import { hasTauri } from "../ipc";
import type { SettingsSection } from "../types";
import { sectionDescription, sectionTitle, statusLabel } from "./format";
import { useSettings } from "./store";
import { Toast } from "./components/Toast";
import { OverviewPage } from "./sections/OverviewPage";
import { DictionariesPage } from "./sections/DictionariesPage";
import { UserPage } from "./sections/UserPage";
import { SystemPage } from "./sections/SystemPage";

const NAV: { section: SettingsSection; icon: string; label: string }[] = [
  { section: "overview", icon: "⌂", label: "输入配置" },
  { section: "dictionaries", icon: "▤", label: "词典管理" },
  { section: "user", icon: "⌁", label: "用户词典" },
  { section: "system", icon: "⚙", label: "数据与诊断" },
];

export function SettingsApp() {
  const { settings, activeSection, setActiveSection, refresh, toast } = useSettings();

  useEffect(() => {
    document.body.className = "settings-body";
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  return (
    <div className="settings-shell">
      <header className="app-topbar">
        <div className="window-controls" aria-hidden="true"><span></span><span></span><span></span></div>
        <div className="topbar-title"><span className="topbar-mark">Y</span><strong>Yivacy IME · 偏好设置</strong></div>
        <div className="topbar-actions"><span className="sync-pill"><span className="sync-dot"></span>{hasTauri ? "服务在线" : "浏览器预览"}</span></div>
      </header>
      <aside className="settings-sidebar">
        <div className="brand"><div className="brand-mark">Y</div><div><strong>Yivacy IME</strong><span>输入法设置</span></div></div>
        <nav className="settings-nav" aria-label="设置导航">
          {NAV.map(({ section, icon, label }) => (
            <button key={section} className={`nav-item ${activeSection === section ? "active" : ""}`} onClick={() => setActiveSection(section)}>
              <span className="nav-icon">{icon}</span>
              <span>{label}</span>
              {section === "user" && settings.user_entries.length ? <span className="nav-count">{settings.user_entries.length}</span> : null}
            </button>
          ))}
        </nav>
        <div className="sidebar-footer">
          <span className="connection-dot"></span>
          <span>{hasTauri ? "本地服务已连接" : "浏览器预览模式"}</span>
          <span className="protocol">IPC v1</span>
        </div>
      </aside>
      <main className="settings-main">
        <header className="settings-header">
          <div>
            <div className="eyebrow">输入法设置 / {activeSection.toUpperCase()}</div>
            <h1>{sectionTitle(activeSection)}</h1>
            <p>{sectionDescription(activeSection)}</p>
          </div>
          <div className="header-actions">
            <div className="engine-pill"><span className={`status-dot status-${settings.engine_status}`}></span><span>引擎状态：{statusLabel(settings.engine_status)}</span></div>
            <button className="secondary-button reset-button" title="刷新设置状态" onClick={() => void refresh()}>↻ 刷新状态</button>
            <button className="icon-button" id="refresh-button" title="刷新状态" aria-label="刷新状态" onClick={() => void refresh()}>↻</button>
          </div>
        </header>
        {renderSection(activeSection)}
      </main>
      {toast ? <Toast message={toast.message} tone={toast.tone} /> : null}
    </div>
  );
}

function renderSection(section: SettingsSection) {
  if (section === "dictionaries") return <DictionariesPage />;
  if (section === "user") return <UserPage />;
  if (section === "system") return <SystemPage />;
  return <OverviewPage />;
}
