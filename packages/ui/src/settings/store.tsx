import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { save as saveFileDialog } from "@tauri-apps/plugin-dialog";
import { hasTauri, invokeSettings } from "../ipc";
import type { SettingsChange } from "../commands";
import { MAX_USER_DICTIONARY_PAGE_SIZE } from "../runtimeContracts";
import { SettingsRecovery } from "./SettingsRecovery";
import {
  getPreviewUserDictionaryPage,
  loadPreviewSettings,
  persistPreviewSettings,
} from "./previewData";
import type {
  ConfigIssue,
  EngineRuntimeStatus,
  SettingsSection,
  SettingsState,
  UserDictionaryLayer,
  UserDictionaryPage,
} from "../types";

type ToastTone = "success" | "error";

/** A settings operation that pauses the engine; the shell stays inert while it runs. */
type BlockingOperation = { title: string; description: string; restart: boolean };

// These changes stop the engine for the duration of the write, so the shell
// must not start a second lifecycle operation until they settle.
const PAUSES_ENGINE: ReadonlySet<SettingsChange["type"]> = new Set(["remove_dictionary", "remove_octagram_model"]);

export type SettingsContextValue = {
  settings: SettingsState;
  activeSection: SettingsSection;
  setActiveSection: (section: SettingsSection) => void;
  engineStatus: EngineRuntimeStatus | null | undefined;
  refresh: () => Promise<void>;
  refreshUserDictionaryCounts: () => Promise<void>;
  refreshEngineStatus: () => Promise<void>;
  restartEngine: () => Promise<void>;
  blocking: BlockingOperation | null;
  update: (
    change: SettingsChange,
    localApply: (draft: SettingsState) => void,
    message?: string,
  ) => Promise<void>;
  getUserDictionaryPage: (layer: UserDictionaryLayer, offset: number) => Promise<UserDictionaryPage | null>;
  deleteUserDictionaryEntry: (layer: UserDictionaryLayer, code: string, text: string) => Promise<boolean>;
  clearUserDictionary: () => Promise<void>;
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
  const settingsQueue = useRef(Promise.resolve());
  const statusInFlight = useRef(false);
  const restartInFlight = useRef(false);
  const [blocking, setBlocking] = useState<BlockingOperation | null>(null);

  useEffect(() => { if (!hasTauri && settings) persistPreviewSettings(settings); }, [settings]);

  useEffect(() => () => window.clearTimeout(toastTimer.current), []);

  const showToast = useCallback((message: string, tone: ToastTone = "success") => {
    setToast({ message, tone });
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), 3200);
  }, []);

  const enqueueSettings = useCallback((operation: () => Promise<void>) => {
    const result = settingsQueue.current.then(operation);
    settingsQueue.current = result.catch(() => {});
    return result;
  }, []);

  /** Applies one settings patch; a provider without loaded settings ignores it. */
  const mutateSettings = useCallback((apply: (current: SettingsState) => SettingsState) => {
    setSettings((current) => current === null ? current : apply(current));
  }, []);

  const readSettings = useCallback(async () => {
    if (!hasTauri) return;
    let failure = "设置读取失败";
    const remote = await invokeSettings("settings_get_state", undefined, (message) => { failure = message; });
    if (remote) {
      setSettings((current) => ({ ...remote, user_dictionary_counts: current?.user_dictionary_counts ?? null }));
      setLoadState({ kind: "ready" });
    } else {
      const issues = await invokeSettings("settings_get_recovery_state", undefined);
      setLoadState({ kind: "error", message: failure, issues: issues ?? [] });
    }
  }, []);

  const refresh = useCallback(() => enqueueSettings(readSettings), [enqueueSettings, readSettings]);

  const refreshUserDictionaryCounts = useCallback(async () => {
    if (!hasTauri) return;
    const counts = await invokeSettings(
      "settings_get_user_dictionary_counts",
      undefined,
      (message) => showToast(message, "error"),
    );
    if (counts !== undefined) mutateSettings((current) => ({ ...current, user_dictionary_counts: counts }));
  }, [mutateSettings, showToast]);

  const invalidateUserDictionary = useCallback(async () => {
    mutateSettings((current) => ({ ...current, user_dictionary_counts: null }));
    if (activeSection === "user") await refreshUserDictionaryCounts();
  }, [activeSection, mutateSettings, refreshUserDictionaryCounts]);

  const refreshEngineStatus = useCallback(async () => {
    if (!hasTauri) {
      setEngineStatus(null);
      return;
    }
    if (statusInFlight.current || restartInFlight.current) return;
    statusInFlight.current = true;
    try {
      const remote = await invokeSettings(
        "settings_get_engine_status",
        undefined,
        (message) => showToast(message, "error"),
      );
      if (remote !== undefined) setEngineStatus(remote);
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
    setBlocking({ title: "正在重启引擎", description: "正在重新加载引擎配置和词库，请稍候。", restart: true });
    try {
      await enqueueSettings(async () => {
        const status = await invokeSettings(
          "settings_restart_engine",
          undefined,
          (message) => showToast(message, "error"),
        );
        if (!status) return;
        setEngineStatus(status);
        await readSettings();
        await invalidateUserDictionary();
        showToast("引擎已重启");
      });
    } finally {
      restartInFlight.current = false;
      setBlocking(null);
    }
  }, [enqueueSettings, readSettings, invalidateUserDictionary, showToast]);

  const update = useCallback<SettingsContextValue["update"]>(
    (change, localApply, message) => {
      const pauses = PAUSES_ENGINE.has(change.type);
      return enqueueSettings(async () => {
        if (pauses) {
          setBlocking({ title: "正在应用更改", description: "正在暂停引擎并写入更改，请稍候。", restart: false });
        }
        try {
          const remote = await invokeSettings("settings_update", { change }, (error) => showToast(error, "error"));
          if (remote) {
            mutateSettings((current) => ({ ...current, ...remote }));
          } else if (!hasTauri) {
            mutateSettings((current) => {
              const draft = structuredClone(current);
              localApply(draft);
              return draft;
            });
          } else {
            return;
          }
          if (message) showToast(message);
        } finally {
          if (pauses) setBlocking(null);
        }
      });
    },
    [enqueueSettings, mutateSettings, showToast],
  );

  const getUserDictionaryPage = useCallback(async (layer: UserDictionaryLayer, offset: number) => {
    if (!hasTauri) return getPreviewUserDictionaryPage(layer, offset, MAX_USER_DICTIONARY_PAGE_SIZE);
    const page = await invokeSettings(
      "settings_get_user_dictionary_page",
      { layer, offset, pageSize: MAX_USER_DICTIONARY_PAGE_SIZE },
      (message) => showToast(message, "error"),
    );
    return page ?? null;
  }, [showToast]);

  const deleteUserDictionaryEntry = useCallback(async (
    layer: UserDictionaryLayer,
    code: string,
    text: string,
  ) => {
    const deleted = await invokeSettings(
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
    const cleared = await invokeSettings(
      "settings_clear_user_dictionary",
      { scope: "all" },
      (message) => showToast(message, "error"),
    );
    if (!cleared) return;
    await refreshUserDictionaryCounts();
    showToast("用户词典已清空");
  }, [refreshUserDictionaryCounts, showToast]);

  const exportUserData = useCallback(async () => {
    try {
      const path = await saveFileDialog({
        title: "导出用户数据",
        defaultPath: "yivacy-user-data.json",
        filters: [{ name: "JSON 文件", extensions: ["json"] }],
      });
      if (!path) return;
      const exported = await invokeSettings(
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
    () => settings ? ({ settings, activeSection, setActiveSection, engineStatus, refresh, refreshUserDictionaryCounts, refreshEngineStatus, restartEngine, blocking, update, getUserDictionaryPage, deleteUserDictionaryEntry, clearUserDictionary, exportUserData, toast, showToast }) : null,
    [settings, activeSection, engineStatus, refresh, refreshUserDictionaryCounts, refreshEngineStatus, restartEngine, blocking, update, getUserDictionaryPage, deleteUserDictionaryEntry, clearUserDictionary, exportUserData, toast, showToast],
  );

  if (loadState.kind === "error") return <SettingsRecovery message={loadState.message} issues={loadState.issues} retry={refresh} />;
  return loadState.kind === "ready" && value ? <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider> : <p role="status">正在读取设置…</p>;
}

export function useSettings(): SettingsContextValue {
  const value = useContext(SettingsContext);
  if (!value) throw new Error("useSettings must be used within a SettingsProvider");
  return value;
}
