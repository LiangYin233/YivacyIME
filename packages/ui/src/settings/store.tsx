import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { save as saveFileDialog } from "@tauri-apps/plugin-dialog";
import { hasTauri, invokeSettings } from "../ipc";
import { SettingsRecovery, type ConfigIssue } from "./SettingsRecovery";
import {
  getPreviewUserDictionaryPage,
  loadPreviewSettings,
  persistPreviewSettings,
} from "./previewData";
import type {
  EngineRuntimeStatus,
  SettingsSection,
  SettingsState,
  UserDictionaryLayer,
  UserDictionaryCounts,
  UserDictionaryPage,
} from "../types";

export const USER_DICTIONARY_PAGE_SIZE = 8;

type ToastTone = "success" | "error";

export type SettingsContextValue = {
  settings: SettingsState;
  activeSection: SettingsSection;
  setActiveSection: (section: SettingsSection) => void;
  engineStatus: EngineRuntimeStatus | null | undefined;
  refresh: () => Promise<void>;
  refreshUserDictionaryCounts: () => Promise<void>;
  refreshEngineStatus: () => Promise<void>;
  restartEngine: () => Promise<void>;
  restartingEngine: boolean;
  update: (
    command: string,
    args: Record<string, unknown>,
    localApply: (draft: SettingsState) => void,
    message?: string,
  ) => Promise<void>;
  getUserDictionaryPage: (layer: UserDictionaryLayer, offset: number) => Promise<UserDictionaryPage | null>;
  deleteUserDictionaryEntry: (layer: UserDictionaryLayer, code: string, text: string) => Promise<boolean>;
  clearUserDictionary: () => Promise<void>;
  resetApplicationData: () => Promise<void>;
  exportUserData: () => Promise<void>;
  toast: { message: string; tone: ToastTone } | null;
  showToast: (message: string, tone?: ToastTone) => void;
};

const SettingsContext = createContext<SettingsContextValue | null>(null);

export function SettingsProvider({ children }: { children: ReactNode }) {
  const [loadState, setLoadState] = useState<{ kind: "loading" } | { kind: "ready" } | { kind: "error"; message: string; issues: ConfigIssue[] }>(() => ({ kind: hasTauri ? "loading" : "ready" }));
  const [settings, setSettings] = useState<SettingsState | null>(() => hasTauri ? null : loadPreviewSettings());
  const [activeSection, setActiveSection] = useState<SettingsSection>("overview");
  const [engineStatus, setEngineStatus] = useState<EngineRuntimeStatus | null | undefined>(hasTauri ? undefined : null);
  const [toast, setToast] = useState<{ message: string; tone: ToastTone } | null>(null);
  const toastTimer = useRef<number | undefined>(undefined);
  const statusInFlight = useRef(false);
  const restartInFlight = useRef(false);
  const [restartingEngine, setRestartingEngine] = useState(false);

  useEffect(() => { if (!hasTauri && settings) persistPreviewSettings(settings); }, [settings]);

  useEffect(() => () => window.clearTimeout(toastTimer.current), []);

  const showToast = useCallback((message: string, tone: ToastTone = "success") => {
    setToast({ message, tone });
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), 3200);
  }, []);

  const refresh = useCallback(async () => {
    if (!hasTauri) return;
    let failure = "设置读取失败";
    const remote = await invokeSettings<Omit<SettingsState, "user_dictionary_counts">>("settings_get_state", undefined, (message) => { failure = message; });
    if (remote) {
      setSettings((current) => ({ ...remote, user_dictionary_counts: current?.user_dictionary_counts ?? null }));
      setLoadState({ kind: "ready" });
    } else {
      const issues = await invokeSettings<ConfigIssue[]>("settings_get_recovery_state");
      setLoadState({ kind: "error", message: failure, issues: issues ?? [] });
    }
  }, []);

  const refreshUserDictionaryCounts = useCallback(async () => {
    if (!hasTauri) return;
    const counts = await invokeSettings<UserDictionaryCounts>(
      "settings_get_user_dictionary_counts",
      undefined,
      (message) => showToast(message, "error"),
    );
    setSettings((current) => ({ ...current!, user_dictionary_counts: counts }));
  }, [showToast]);

  const invalidateUserDictionary = useCallback(async () => {
    setSettings((current) => ({ ...current!, user_dictionary_counts: null }));
    if (activeSection === "user") await refreshUserDictionaryCounts();
  }, [activeSection, refreshUserDictionaryCounts]);

  const refreshEngineStatus = useCallback(async () => {
    if (!hasTauri) {
      setEngineStatus(null);
      return;
    }
    if (statusInFlight.current || restartInFlight.current) return;
    statusInFlight.current = true;
    try {
      const remote = await invokeSettings<EngineRuntimeStatus | null>(
        "settings_get_engine_status",
        undefined,
        (message) => showToast(message, "error"),
      );
      setEngineStatus(remote);
    } finally {
      statusInFlight.current = false;
    }
  }, [showToast]);

  const restartEngine = useCallback(async () => {
    if (!hasTauri) {
      showToast("请在桌面应用中重启引擎", "error");
      return;
    }
    if (restartInFlight.current) return;
    restartInFlight.current = true;
    setRestartingEngine(true);
    try {
      const status = await invokeSettings<EngineRuntimeStatus>(
        "settings_restart_engine",
        undefined,
        (message) => showToast(message, "error"),
      );
      if (!status) return;
      setEngineStatus(status);
      await refresh();
      await invalidateUserDictionary();
      showToast("引擎已重启");
    } finally {
      restartInFlight.current = false;
      setRestartingEngine(false);
    }
  }, [refresh, invalidateUserDictionary, showToast]);

  const update = useCallback<SettingsContextValue["update"]>(
    async (command, args, localApply, message) => {
      const remote = await invokeSettings<Partial<SettingsState>>(command, args, (error) => showToast(error, "error"));
      if (hasTauri && !remote) return;
      if (remote) {
        setSettings((current) => ({ ...current!, ...remote }));
      } else {
        setSettings((current) => {
          const draft = structuredClone(current!);
          localApply(draft);
          return draft;
        });
      }
      if (message) showToast(message);
    },
    [showToast],
  );

  const getUserDictionaryPage = useCallback(async (layer: UserDictionaryLayer, offset: number) => {
    if (!hasTauri) return getPreviewUserDictionaryPage(layer, offset, USER_DICTIONARY_PAGE_SIZE);
    const page = await invokeSettings<UserDictionaryPage>(
      "settings_get_user_dictionary_page",
      { layer, offset, pageSize: USER_DICTIONARY_PAGE_SIZE },
      (message) => showToast(message, "error"),
    );
    return page;
  }, [showToast]);

  const deleteUserDictionaryEntry = useCallback(async (
    layer: UserDictionaryLayer,
    code: string,
    text: string,
  ) => {
    const deleted = await invokeSettings<boolean>(
      "settings_delete_user_entry",
      { layer, code, text },
      (message) => showToast(message, "error"),
    );
    if (!deleted) return false;
    await refreshUserDictionaryCounts();
    return true;
  }, [refreshUserDictionaryCounts, showToast]);

  const clearUserDictionary = useCallback(async () => {
    if (!window.confirm("确定清空全部用户词条吗？此操作无法撤销。")) return;
    const cleared = await invokeSettings<boolean>(
      "settings_clear_user_dictionary",
      { scope: "all" },
      (message) => showToast(message, "error"),
    );
    if (!cleared) return;
    await refreshUserDictionaryCounts();
    showToast("用户词典已清空");
  }, [refreshUserDictionaryCounts, showToast]);

  const resetApplicationData = useCallback(async () => {
    if (!hasTauri) {
      showToast("请在桌面应用中重置应用数据", "error");
      return;
    }
    const dataDirectory = settings?.data_dir || "本机数据目录";
    const confirmed = window.confirm(
      `将清空此数据目录中的全部内容：\n${dataDirectory}\n\n包括导入词库、搭配模型、输入与外观设置、用户词条、日志和临时文件。操作无法撤销。完成后将恢复默认设置并重启引擎。\n\n是否继续？`,
    );
    if (!confirmed) return;

    let reset = false;
    try {
      reset = (await invokeSettings<boolean>(
        "settings_reset_application_data",
        undefined,
        (message) => showToast(message, "error"),
      )) === true;
    } finally {
      await refresh();
      await refreshEngineStatus();
      await invalidateUserDictionary();
    }
    if (reset) showToast("应用数据已重置，默认设置已恢复");
  }, [settings?.data_dir, refresh, refreshEngineStatus, invalidateUserDictionary, showToast]);

  const exportUserData = useCallback(async () => {
    try {
      const path = await saveFileDialog({
        title: "导出用户数据",
        defaultPath: "yivacy-user-data.json",
        filters: [{ name: "JSON 文件", extensions: ["json"] }],
      });
      if (!path) return;
      const exported = await invokeSettings<boolean>(
        "settings_export_user_data",
        { path },
        (message) => showToast(message, "error"),
      );
      if (!exported) return;
      showToast("用户数据已导出");
    } catch (error) {
      showToast(`无法导出用户数据：${String(error)}`, "error");
    }
  }, [showToast]);

  useEffect(() => { void refresh(); }, [refresh]);

  const value = useMemo<SettingsContextValue | null>(
    () => settings ? ({ settings, activeSection, setActiveSection, engineStatus, refresh, refreshUserDictionaryCounts, refreshEngineStatus, restartEngine, restartingEngine, update, getUserDictionaryPage, deleteUserDictionaryEntry, clearUserDictionary, resetApplicationData, exportUserData, toast, showToast }) : null,
    [settings, activeSection, engineStatus, refresh, refreshUserDictionaryCounts, refreshEngineStatus, restartEngine, restartingEngine, update, getUserDictionaryPage, deleteUserDictionaryEntry, clearUserDictionary, resetApplicationData, exportUserData, toast, showToast],
  );

  if (loadState.kind === "error") return <SettingsRecovery message={loadState.message} issues={loadState.issues} retry={refresh} />;
  return loadState.kind === "ready" && value ? <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider> : <p role="status">正在读取设置…</p>;
}

export function useSettings(): SettingsContextValue {
  const value = useContext(SettingsContext);
  if (!value) throw new Error("useSettings must be used within a SettingsProvider");
  return value;
}
