import { useEffect, useRef, type ComponentType } from "react";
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
import { useSettings } from "./store";
import { Toast } from "./components/Toast";
import { ImportOverlay } from "./components/ImportOverlay";
import { OverviewPage } from "./sections/OverviewPage";
import { DictionariesPage } from "./sections/DictionariesPage";
import { OctagramPage } from "./sections/OctagramPage";
import { UserPage } from "./sections/UserPage";
import { SystemPage } from "./sections/SystemPage";

const SECTIONS: Record<SettingsSection, {
  title: string;
  Icon: ComponentType<SvgIconProps>;
  Page: ComponentType;
}> = {
  overview: { title: "输入配置", Icon: HomeOutlinedIcon, Page: OverviewPage },
  appearance: { title: "候选框外观", Icon: PaletteOutlinedIcon, Page: AppearancePage },
  dictionaries: { title: "词典管理", Icon: LibraryBooksOutlinedIcon, Page: DictionariesPage },
  octagram: { title: "搭配模型", Icon: HubOutlinedIcon, Page: OctagramPage },
  user: { title: "用户词典", Icon: PersonOutlinedIcon, Page: UserPage },
  system: { title: "系统设置", Icon: SettingsOutlinedIcon, Page: SystemPage },
};

export function SettingsApp() {
  const { settings, activeSection, setActiveSection, refreshEngineStatus, engineStatus, restartEngine, restartingEngine, toast } = useSettings();
  const dictionaryCounts = settings.user_dictionary_counts;
  const { title, Page } = SECTIONS[activeSection];
  const restartButtonRef = useRef<HTMLButtonElement>(null);
  const restartOverlayRef = useRef<HTMLDivElement>(null);
  const wasRestarting = useRef(false);

  useEffect(() => {
    if (restartingEngine) restartOverlayRef.current?.focus();
    else if (wasRestarting.current) restartButtonRef.current?.focus();
    wasRestarting.current = restartingEngine;
  }, [restartingEngine]);

  useEffect(() => {
    document.documentElement.classList.add("settings-document");
    document.body.classList.add("settings-body");
    return () => {
      document.documentElement.classList.remove("settings-document");
      document.body.classList.remove("settings-body");
    };
  }, []);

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
    <>
      <div className="settings-shell" aria-busy={restartingEngine} inert={restartingEngine}>
        <aside className="settings-sidebar">
          <nav className="settings-nav" aria-label="设置导航">
            {(Object.keys(SECTIONS) as SettingsSection[]).map((section) => {
              const { title, Icon } = SECTIONS[section];
              return <button key={section} className={`nav-item ${activeSection === section ? "active" : ""}`} aria-current={activeSection === section ? "page" : undefined} onClick={() => setActiveSection(section)}>
                <span className="nav-icon"><Icon fontSize="inherit" /></span>
                <span>{title}</span>
                {section === "user" ? <span className="nav-count" title="永久层 / 调频层" aria-label={`永久层 ${dictionaryCounts?.permanent_count ?? "不可用"} 条，调频层 ${dictionaryCounts?.frequency_count ?? "不可用"} 条`}>
                  {dictionaryCounts ? `${dictionaryCounts.permanent_count.toLocaleString()} / ${dictionaryCounts.frequency_count.toLocaleString()}` : "— / —"}
                </span> : null}
              </button>;
            })}
          </nav>
          <div className="brand"><img className="brand-logo" src={logoUrl} alt="Yivacy IME" /></div>
        </aside>
        <main className="settings-main">
          {/* `.settings-main` is the scroll container so the sidebar stays put;
              this inner block carries the centred reading width. */}
          <div className="settings-content">
            <header className="settings-header">
              <div>
                <h1>{title}</h1>
              </div>
              <div className="header-actions">
                <div className={`engine-pill ${engineStatus === undefined ? "engine-checking" : engineStatus ? "" : "engine-offline"}`}>
                  <span className={`status-dot ${engineStatus === undefined ? "status-checking" : engineStatus ? "status-running" : "status-unavailable"}`}></span>
                  <span>引擎状态：{engineStateLabel}</span>
                </div>
              </div>
            </header>
            <Page />
          </div>
        </main>
        {toast ? <Toast message={toast.message} tone={toast.tone} /> : null}
        <button ref={restartButtonRef} className="engine-restart-button" id="restart-engine" disabled={restartingEngine} aria-busy={restartingEngine} onClick={() => void restartEngine()}>
          <RestartAltOutlinedIcon fontSize="small" />
          <span>{restartingEngine ? "正在重启…" : "重启引擎"}</span>
        </button>
      </div>
      {restartingEngine ? (
        <ImportOverlay
          ref={restartOverlayRef}
          titleId="engine-restart-title"
          title="正在重启引擎"
          description="正在重新加载引擎配置和词库，请稍候。"
        />
      ) : null}
    </>
  );
}
