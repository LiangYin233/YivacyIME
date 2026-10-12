import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { downloadJson, hasTauri, invokeSettings } from "../ipc";
import type { SettingsSection, SettingsState } from "../types";

const defaultSettings: SettingsState = {
  profile_id: "pinyin",
  shortcut: "Ctrl + Space",
  learning_enabled: true,
  data_dir: "%LOCALAPPDATA%\\YivacyIME",
  log_level: "warn",
  active_pack: "暂无启用词库",
  engine_status: "running",
  tsf_status: "registered",
  dictionaries: [],
  user_entries: [],
};

function cloneDefault(): SettingsState {
  return structuredClone(defaultSettings);
}

function isDefaultDemoEntry(entry: SettingsState["user_entries"][number]): boolean {
  return (
    (entry.id === "1" && entry.text === "隐私计算" && entry.code === "ysjs")
    || (entry.id === "2" && entry.text === "输入法" && entry.code === "srf")
    || (entry.id === "3" && entry.text === "候选快照" && entry.code === "hxkz")
  );
}

function loadLocalSettings(): SettingsState {
  try {
    const stored = localStorage.getItem("yivacy-settings");
    if (stored) {
      const merged = { ...cloneDefault(), ...JSON.parse(stored) } as SettingsState;
      merged.profile_id = "pinyin";
      merged.dictionaries = merged.dictionaries.filter((item) => item.id.startsWith("import-"));
      merged.user_entries = merged.user_entries.filter((entry) => !isDefaultDemoEntry(entry));
      if (merged.active_pack.startsWith("内置词库")) merged.active_pack = "暂无启用词库";
      return merged;
    }
  } catch {
    // Local preview can run with storage disabled.
  }
  return cloneDefault();
}

function persistSettings(settings: SettingsState) {
  try {
    localStorage.setItem("yivacy-settings", JSON.stringify(settings));
  } catch {
    /* optional preview persistence */
  }
}

type ToastTone = "success" | "error";

export type SettingsContextValue = {
  settings: SettingsState;
  activeSection: SettingsSection;
  setActiveSection: (section: SettingsSection) => void;
  refresh: () => Promise<void>;
  applyRuntime: () => Promise<void>;
  applyingRuntime: boolean;
  update: (
    command: string,
    args: Record<string, unknown>,
    localApply: (draft: SettingsState) => void,
    message?: string,
  ) => Promise<void>;
  clearUserData: () => Promise<void>;
  exportUserData: () => Promise<void>;
  exportDiagnostics: () => void;
  toast: { message: string; tone: ToastTone } | null;
  showToast: (message: string, tone?: ToastTone) => void;
};

const SettingsContext = createContext<SettingsContextValue | null>(null);

export function SettingsProvider({ children }: { children: ReactNode }) {
  const [settings, setSettings] = useState<SettingsState>(loadLocalSettings);
  const [activeSection, setActiveSection] = useState<SettingsSection>("overview");
  const [toast, setToast] = useState<{ message: string; tone: ToastTone } | null>(null);
  const toastTimer = useRef<number | undefined>(undefined);
  const applyInFlight = useRef(false);
  const [applyingRuntime, setApplyingRuntime] = useState(false);

  useEffect(() => persistSettings(settings), [settings]);

  useEffect(() => () => window.clearTimeout(toastTimer.current), []);

  const showToast = useCallback((message: string, tone: ToastTone = "success") => {
    setToast({ message, tone });
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), 3200);
  }, []);

  const refresh = useCallback(async () => {
    const remote = await invokeSettings<SettingsState>("settings_get_state", undefined, (message) => showToast(message, "error"));
    if (remote) setSettings(remote);
  }, [showToast]);

  const applyRuntime = useCallback(async () => {
    if (!hasTauri) {
      showToast("请在应用中应用配置");
      return;
    }
    if (applyInFlight.current) return;
    applyInFlight.current = true;
    setApplyingRuntime(true);
    try {
      const result = await invokeSettings<{ accepted: boolean; generation: number; status: string }>(
        "settings_apply_runtime",
        {
          request: {
            profile_id: settings.profile_id,
            dictionary_ids: settings.dictionaries.filter((item) => item.enabled && item.id.startsWith("import-")).map((item) => item.id),
            learning_enabled: settings.learning_enabled,
            log_level: settings.log_level,
          },
        },
        (message) => showToast(message, "error"),
      );
      if (!result) return;
      await refresh();
      showToast(result.accepted ? "配置已应用" : "配置应用失败", result.accepted ? "success" : "error");
    } finally {
      applyInFlight.current = false;
      setApplyingRuntime(false);
    }
  }, [settings.profile_id, settings.dictionaries, settings.learning_enabled, settings.log_level, refresh, showToast]);

  const update = useCallback<SettingsContextValue["update"]>(
    async (command, args, localApply, message) => {
      const remote = await invokeSettings<SettingsState>(command, args, (error) => showToast(error, "error"));
      if (hasTauri && !remote) return;
      if (remote) {
        setSettings(remote);
      } else {
        setSettings((current) => {
          const draft = structuredClone(current);
          localApply(draft);
          return draft;
        });
      }
      if (message) showToast(message);
    },
    [showToast],
  );

  const clearUserData = useCallback(async () => {
    if (!window.confirm("确定清空全部用户词条吗？此操作无法撤销。")) return;
    await update("settings_reset_user_data", { profile_id: settings.profile_id }, (draft) => { draft.user_entries = []; }, "用户词典已清空");
  }, [settings.profile_id, update]);

  const exportUserData = useCallback(async () => {
    const remote = await invokeSettings<{ operation_id: string }>(
      "settings_export_user_data",
      { profile_id: settings.profile_id, format: "json" },
      (message) => showToast(message, "error"),
    );
    const payload = JSON.stringify({ format_version: 1, schema_version: 1, entries: settings.user_entries }, null, 2);
    downloadJson("yivacy-user-data.json", payload);
    showToast(remote ? `导出任务 ${remote.operation_id} 已完成` : "用户数据已导出");
  }, [settings.profile_id, settings.user_entries, showToast]);

  const exportDiagnostics = useCallback(() => {
    const payload = {
      product: "Yivacy IME",
      generated_at: new Date().toISOString(),
      engine_status: settings.engine_status,
      tsf_status: settings.tsf_status,
      profile_id: settings.profile_id,
      protocol: { settings: 1, candidate: 1, engine: 1 },
    };
    downloadJson("yivacy-diagnostics.json", JSON.stringify(payload, null, 2));
    showToast("诊断报告已导出");
  }, [settings.engine_status, settings.tsf_status, settings.profile_id, showToast]);

  const value = useMemo<SettingsContextValue>(
    () => ({ settings, activeSection, setActiveSection, refresh, applyRuntime, applyingRuntime, update, clearUserData, exportUserData, exportDiagnostics, toast, showToast }),
    [settings, activeSection, refresh, applyRuntime, applyingRuntime, update, clearUserData, exportUserData, exportDiagnostics, toast, showToast],
  );

  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}

export function useSettings(): SettingsContextValue {
  const value = useContext(SettingsContext);
  if (!value) throw new Error("useSettings must be used within a SettingsProvider");
  return value;
}
