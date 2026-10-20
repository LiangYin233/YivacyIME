import { useEffect, type ComponentType } from "react";
import type { SvgIconProps } from "@mui/material/SvgIcon";
import PaletteOutlinedIcon from "@mui/icons-material/PaletteOutlined";
import { AppearancePage } from "./sections/AppearancePage";
import HomeOutlinedIcon from "@mui/icons-material/HomeOutlined";
import HubOutlinedIcon from "@mui/icons-material/HubOutlined";
import LibraryBooksOutlinedIcon from "@mui/icons-material/LibraryBooksOutlined";
import PersonOutlinedIcon from "@mui/icons-material/PersonOutlined";
import RestartAltOutlinedIcon from "@mui/icons-material/RestartAltOutlined";
import SettingsOutlinedIcon from "@mui/icons-material/SettingsOutlined";
import logoUrl from "../../../../assets/logoWithBg.svg?no-inline";
import type { SettingsSection } from "../types";
import { sectionDescription, sectionTitle } from "./format";
import { useSettings } from "./store";
import { Toast } from "./components/Toast";
import { OverviewPage } from "./sections/OverviewPage";
import { DictionariesPage } from "./sections/DictionariesPage";
import { OctagramPage } from "./sections/OctagramPage";
import { UserPage } from "./sections/UserPage";
import { SystemPage } from "./sections/SystemPage";

const NAV: { section: SettingsSection; Icon: ComponentType<SvgIconProps>; label: string }[] = [
  { section: "overview", Icon: HomeOutlinedIcon, label: "输入配置" },
  { section: "appearance", Icon: PaletteOutlinedIcon, label: "候选框外观" },
  { section: "dictionaries", Icon: LibraryBooksOutlinedIcon, label: "词典管理" },
  { section: "octagram", Icon: HubOutlinedIcon, label: "搭配模型" },
  { section: "user", Icon: PersonOutlinedIcon, label: "用户词典" },
  { section: "system", Icon: SettingsOutlinedIcon, label: "系统设置" },
];

export function SettingsApp() {
  const { settings, activeSection, setActiveSection, refresh, refreshEngineStatus, engineStatus, restartEngine, restartingEngine, toast } = useSettings();
  const dictionaryCounts = settings.user_dictionary_counts;
  const description = sectionDescription(activeSection);

  useEffect(() => {
    document.documentElement.classList.add("settings-document");
    document.body.classList.add("settings-body");
    return () => {
      document.documentElement.classList.remove("settings-document");
      document.body.classList.remove("settings-body");
    };
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    void refreshEngineStatus();
    const timer = window.setInterval(() => void refreshEngineStatus(), 5000);
    return () => window.clearInterval(timer);
  }, [refreshEngineStatus]);

  const engineStateLabel = engineStatus === undefined
    ? "检查中"
    : engineStatus
      ? "运行中"
      : "未连接";

  return (
    <div className="settings-shell">
      <aside className="settings-sidebar">
        <nav className="settings-nav" aria-label="设置导航">
          {NAV.map(({ section, Icon, label }) => (
            <button key={section} className={`nav-item ${activeSection === section ? "active" : ""}`} aria-current={activeSection === section ? "page" : undefined} onClick={() => setActiveSection(section)}>
              <span className="nav-icon"><Icon fontSize="inherit" /></span>
              <span>{label}</span>
              {section === "user" ? <span className="nav-count" title="永久层 / 调频层" aria-label={`永久层 ${dictionaryCounts?.permanent_count ?? "不可用"} 条，调频层 ${dictionaryCounts?.frequency_count ?? "不可用"} 条`}>
                {dictionaryCounts ? `${dictionaryCounts.permanent_count.toLocaleString()} / ${dictionaryCounts.frequency_count.toLocaleString()}` : "— / —"}
              </span> : null}
            </button>
          ))}
        </nav>
        <div className="brand"><img className="brand-logo" src={logoUrl} alt="Yivacy IME" /></div>
      </aside>
      <main className="settings-main">
        {/* `.settings-main` is the scroll container so the sidebar stays put;
            this inner block carries the centred reading width. */}
        <div className="settings-content">
          <header className="settings-header">
            <div>
              <h1>{sectionTitle(activeSection)}</h1>
              {description ? <p>{description}</p> : null}
            </div>
            <div className="header-actions">
              <div className={`engine-pill ${engineStatus === undefined ? "engine-checking" : engineStatus ? "" : "engine-offline"}`}>
                <span className={`status-dot ${engineStatus === undefined ? "status-checking" : engineStatus ? "status-running" : "status-unavailable"}`}></span>
                <span>引擎状态：{engineStateLabel}</span>
              </div>
            </div>
          </header>
          {renderSection(activeSection)}
        </div>
      </main>
      {toast ? <Toast message={toast.message} tone={toast.tone} /> : null}
      <button className="engine-restart-button" id="restart-engine" disabled={restartingEngine} aria-busy={restartingEngine} onClick={() => void restartEngine()}>
        <RestartAltOutlinedIcon fontSize="small" />
        <span>{restartingEngine ? "正在重启…" : "重启引擎"}</span>
      </button>
    </div>
  );
}

function renderSection(section: SettingsSection) {
  if (section === "appearance") return <AppearancePage />;
  if (section === "dictionaries") return <DictionariesPage />;
  if (section === "octagram") return <OctagramPage />;
  if (section === "user") return <UserPage />;
  if (section === "system") return <SystemPage />;
  return <OverviewPage />;
}
