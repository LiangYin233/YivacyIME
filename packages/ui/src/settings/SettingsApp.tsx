import { useEffect, useRef, type ComponentType } from "react";
import { listen } from "@tauri-apps/api/event";
import { hasTauri, invokeSettings } from "../ipc";
import type { SvgIconProps } from "@mui/material/SvgIcon";
import PaletteOutlinedIcon from "@mui/icons-material/PaletteOutlined";
import { AppearancePage } from "./sections/AppearancePage";
import HomeOutlinedIcon from "@mui/icons-material/HomeOutlined";
import HubOutlinedIcon from "@mui/icons-material/HubOutlined";
import LibraryBooksOutlinedIcon from "@mui/icons-material/LibraryBooksOutlined";
import PersonOutlinedIcon from "@mui/icons-material/PersonOutlined";
import RefreshOutlinedIcon from "@mui/icons-material/RefreshOutlined";
import RestartAltOutlinedIcon from "@mui/icons-material/RestartAltOutlined";
import SettingsOutlinedIcon from "@mui/icons-material/SettingsOutlined";
import logoUrl from "../../../../assets/logoWithoutBg.svg?no-inline";
import type { SettingsSection } from "../types";
import { useSettings } from "./store";
import { ImportOverlay } from "./components/ImportOverlay";
import { OverviewPage } from "./sections/OverviewPage";
import { DictionariesPage, DictionaryImportButton } from "./sections/DictionariesPage";
import { OctagramPage } from "./sections/OctagramPage";
import { UserPage } from "./sections/UserPage";
import { SystemPage } from "./sections/SystemPage";
import { GuidePage } from "./sections/GuidePage";

type SidebarSection = Exclude<SettingsSection, "guide">;

const SECTIONS: Record<SidebarSection, {
  title: string;
  Icon: ComponentType<SvgIconProps>;
  Page: ComponentType;
}> = {
  overview: { title: "输入配置", Icon: HomeOutlinedIcon, Page: OverviewPage },
  appearance: { title: "候选框外观", Icon: PaletteOutlinedIcon, Page: AppearancePage },
  dictionaries: { title: "词典管理", Icon: LibraryBooksOutlinedIcon, Page: DictionariesPage },
  octagram: { title: "语言模型", Icon: HubOutlinedIcon, Page: OctagramPage },
  user: { title: "用户词典", Icon: PersonOutlinedIcon, Page: UserPage },
  system: { title: "系统设置", Icon: SettingsOutlinedIcon, Page: SystemPage },
};

type EngineState = "checking" | "online" | "offline";

const ENGINE_STATE: Record<EngineState, { label: string; pill: string; dot: string }> = {
  checking: { label: "检查中", pill: "engine-checking", dot: "status-checking" },
  online: { label: "运行中", pill: "", dot: "status-running" },
  offline: { label: "未连接", pill: "engine-offline", dot: "status-unavailable" },
};

export function SettingsApp() {
  const {
    activeSection, setActiveSection, refresh, refreshEngineStatus, discardEngineStatus,
    engineStatus, restartEngine, restartPending, blocking, toast, showToast,
  } = useSettings();
  const isGuide = activeSection === "guide";
  const { title, Page } = isGuide ? SECTIONS.overview : SECTIONS[activeSection];
  const restartButtonRef = useRef<HTMLButtonElement>(null);
  const blockingOverlayRef = useRef<HTMLDivElement>(null);
  const lastFocused = useRef<HTMLElement | null>(null);
  const wasBlocking = useRef(false);
  const busy = blocking !== null;

  useEffect(() => {
    if (busy) blockingOverlayRef.current?.focus();
    else if (wasBlocking.current) {
      const target = lastFocused.current;
      if (target && document.contains(target)) target.focus();
      else restartButtonRef.current?.focus();
    }
    wasBlocking.current = busy;
  }, [busy]);

  useEffect(() => {
    document.documentElement.classList.add("settings-document");
    document.body.classList.add("settings-body");
    return () => {
      document.documentElement.classList.remove("settings-document");
      document.body.classList.remove("settings-body");
    };
  }, []);

  useEffect(() => {
    let disposed = false;
    let visible: boolean | undefined;
    let timer: number | undefined;
    let unlisten: (() => void) | undefined;
    const setVisible = (next: boolean) => {
      if (disposed || next === visible) return;
      visible = next;
      window.clearInterval(timer);
      if (!visible) return discardEngineStatus();
      void refreshEngineStatus();
      timer = window.setInterval(() => void refreshEngineStatus(), 5000);
    };
    const watch = async () => {
      if (hasTauri) {
        const stop = await listen<boolean>("settings-visibility", ({ payload }) => setVisible(payload));
        if (disposed) return stop();
        unlisten = stop;
      }
      // Subscribe first: a show/hide event wins over an older startup snapshot.
      const initial = await invokeSettings("settings_window_visible", undefined, (message) => showToast(message, "error"));
      if (visible === undefined && initial !== undefined) setVisible(initial);
    };
    void watch().catch((error) => showToast(String(error), "error"));
    return () => {
      disposed = true;
      unlisten?.();
      window.clearInterval(timer);
      discardEngineStatus();
    };
  }, [discardEngineStatus, refreshEngineStatus, showToast]);

  const state: EngineState = engineStatus === undefined ? "checking" : engineStatus ? "online" : "offline";
  const engineState = ENGINE_STATE[state];

  return (
    <>
      {isGuide ? (
        <div onFocusCapture={(event) => { lastFocused.current = event.target as HTMLElement; }}>
          <GuidePage />
        </div>
      ) : (
        <div
          className="settings-shell"
          aria-busy={busy}
          inert={busy}
          onFocusCapture={(event) => { lastFocused.current = event.target as HTMLElement; }}
        >
          <aside className="settings-sidebar">
            <div className="brand">
              <img className="brand-logo" src={logoUrl} alt="Yivacy IME" />
            </div>
            <nav className="settings-nav" aria-label="设置导航">
              {(Object.keys(SECTIONS) as SidebarSection[]).map((section) => {
                const { title: navTitle, Icon } = SECTIONS[section];
                return <button key={section} className={`nav-item ${activeSection === section ? "active" : ""}`} aria-current={activeSection === section ? "page" : undefined} onClick={() => setActiveSection(section)}>
                  <span className="nav-icon"><Icon fontSize="inherit" /></span>
                  <span>{navTitle}</span>
                </button>;
              })}
            </nav>
            <div className="sidebar-footer">
              <div className={`sidebar-engine-bar ${engineState.pill}`}>
                <div className="sidebar-engine-status" title={`引擎状态：${engineState.label}`}>
                  <span className={`status-dot ${engineState.dot}`}></span>
                  <span>引擎{engineState.label}</span>
                </div>
                <button
                  ref={restartButtonRef}
                  className="sidebar-restart-button"
                  id="restart-engine"
                  type="button"
                  title="重启引擎"
                  aria-label="重启引擎"
                  disabled={busy}
                  aria-busy={busy}
                  onClick={() => void restartEngine()}
                >
                  <RestartAltOutlinedIcon fontSize="inherit" />
                  <span>{blocking?.restart ? "重启中" : "重启"}</span>
                </button>
              </div>
            </div>
          </aside>
          <main className="settings-workspace">
            <div className="settings-main" key={activeSection}>
              <div className="settings-content">
                <header className="settings-header">
                  <h1>{title}</h1>
                  {activeSection === "dictionaries" && <DictionaryImportButton />}
                  {activeSection === "overview" && (
                    <button
                      className="settings-header-action"
                      type="button"
                      aria-label="刷新设置状态"
                      disabled={busy}
                      onClick={() => { void refresh(); void refreshEngineStatus(); }}
                    >
                      <RefreshOutlinedIcon fontSize="inherit" aria-hidden="true" />
                      <span>刷新</span>
                    </button>
                  )}
                </header>
                <Page />
              </div>
            </div>
            {restartPending && (
              <div className="restart-notice">
                <span role="status">设置已保存，重启引擎后生效</span>
                <button type="button" className="secondary-button" disabled={busy} onClick={() => void restartEngine()}>
                  立即重启
                </button>
              </div>
            )}
          </main>
        </div>
      )}
      {toast ? (
        <div className={`toast toast-${toast.tone}`} role={toast.tone === "error" ? "alert" : "status"} aria-atomic="true">
          {toast.message}
        </div>
      ) : null}
      {blocking ? (
        <ImportOverlay
          ref={blockingOverlayRef}
          titleId="settings-blocking-title"
          title={blocking.title}
          description={blocking.description}
        />
      ) : null}
    </>
  );
}
