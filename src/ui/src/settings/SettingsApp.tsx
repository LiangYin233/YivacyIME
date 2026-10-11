import { useEffect, type ComponentType } from "react";
import type { SvgIconProps } from "@mui/material/SvgIcon";
import HomeOutlinedIcon from "@mui/icons-material/HomeOutlined";
import LibraryBooksOutlinedIcon from "@mui/icons-material/LibraryBooksOutlined";
import PersonOutlinedIcon from "@mui/icons-material/PersonOutlined";
import SettingsOutlinedIcon from "@mui/icons-material/SettingsOutlined";
import RefreshOutlinedIcon from "@mui/icons-material/RefreshOutlined";
import { hasTauri } from "../ipc";
import type { SettingsSection } from "../types";
import { sectionDescription, sectionTitle, statusLabel } from "./format";
import { useSettings } from "./store";
import { Toast } from "./components/Toast";
import { OverviewPage } from "./sections/OverviewPage";
import { DictionariesPage } from "./sections/DictionariesPage";
import { UserPage } from "./sections/UserPage";
import { SystemPage } from "./sections/SystemPage";

const NAV: { section: SettingsSection; Icon: ComponentType<SvgIconProps>; label: string }[] = [
  { section: "overview", Icon: HomeOutlinedIcon, label: "输入配置" },
  { section: "dictionaries", Icon: LibraryBooksOutlinedIcon, label: "词典管理" },
  { section: "user", Icon: PersonOutlinedIcon, label: "用户词典" },
  { section: "system", Icon: SettingsOutlinedIcon, label: "数据与诊断" },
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
      <aside className="settings-sidebar">
        <div className="brand"><div className="brand-mark">Y</div><div><strong>Yivacy IME</strong><span>输入法设置</span></div></div>
        <nav className="settings-nav" aria-label="设置导航">
          {NAV.map(({ section, Icon, label }) => (
            <button key={section} className={`nav-item ${activeSection === section ? "active" : ""}`} onClick={() => setActiveSection(section)}>
              <span className="nav-icon"><Icon fontSize="inherit" /></span>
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
        {/* `.settings-main` is the scroll container so the sidebar stays put;
            this inner block carries the centred reading width. */}
        <div className="settings-content">
          <header className="settings-header">
            <div>
              <div className="eyebrow">输入法设置 / {activeSection.toUpperCase()}</div>
              <h1>{sectionTitle(activeSection)}</h1>
              <p>{sectionDescription(activeSection)}</p>
            </div>
            <div className="header-actions">
              <div className="engine-pill"><span className={`status-dot status-${settings.engine_status}`}></span><span>引擎状态：{statusLabel(settings.engine_status)}</span></div>
              <button className="secondary-button reset-button" title="刷新设置状态" onClick={() => void refresh()}><RefreshOutlinedIcon fontSize="inherit" /> 刷新状态</button>
              <button className="icon-button" id="refresh-button" title="刷新状态" aria-label="刷新状态" onClick={() => void refresh()}><RefreshOutlinedIcon fontSize="inherit" /></button>
            </div>
          </header>
          {renderSection(activeSection)}
        </div>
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
