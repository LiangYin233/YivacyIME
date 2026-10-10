import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { downloadJson, hasTauri, invokeSettings } from "../ipc";
import type { SettingsSection, SettingsState } from "../types";

const defaultSettings: SettingsState = {
  profile_id: "pinyin",
  shortcut: "Ctrl + Space",
  learning_enabled: true,
  data_dir: "%LOCALAPPDATA%\\YivacyIME",
  log_level: "warn",
  active_pack: "内置中文词库 · 2025.02",
  engine_status: "running",
  tsf_status: "registered",
  dictionaries: [
    { id: "builtin-zh", name: "内置中文词库", entries: 184320, hash: "sha256: 8d93…a21f", license: "MIT", enabled: true, source: "Yivacy 官方" },
    { id: "user-terms", name: "用户词典", entries: 128, hash: "本地生成", license: "用户数据", enabled: true, source: "本机" },
  ],
  user_entries: [
    { id: "1", text: "隐私计算", code: "ysjs", frequency: 42, updated: "今天 09:24" },
    { id: "2", text: "输入法", code: "srf", frequency: 31, updated: "昨天 18:12" },
    { id: "3", text: "候选快照", code: "hxkz", frequency: 18, updated: "3 天前" },
  ],
};

function cloneDefault(): SettingsState {
  return structuredClone(defaultSettings);
}

function loadLocalSettings(): SettingsState {
  try {
    const stored = localStorage.getItem("yivacy-settings");
    if (stored) {
      const merged = { ...cloneDefault(), ...JSON.parse(stored) } as SettingsState;
      merged.profile_id = "pinyin";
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
    () => ({ settings, activeSection, setActiveSection, refresh, update, clearUserData, exportUserData, exportDiagnostics, toast, showToast }),
    [settings, activeSection, refresh, update, clearUserData, exportUserData, exportDiagnostics, toast, showToast],
  );

  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}

export function useSettings(): SettingsContextValue {
  const value = useContext(SettingsContext);
  if (!value) throw new Error("useSettings must be used within a SettingsProvider");
  return value;
}
