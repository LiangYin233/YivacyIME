import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { downloadJson, hasTauri, invokeSettings } from "../ipc";
import type { EngineRuntimeStatus, SettingsSection, SettingsState } from "../types";

const previewDataDirectory = typeof __YIVACY_PREVIEW_DATA_DIR__ === "undefined"
  ? ""
  : __YIVACY_PREVIEW_DATA_DIR__;

const defaultSettings: SettingsState = {
  learning_enabled: true,
  default_dictionary_enabled: true,
  max_correction_edits: 1,
  candidate_preference: "balanced",
  user_context_weight_percent: 20,
  boundary_penalty_units: 32,
  data_dir: previewDataDirectory,
  log_level: "warn",
  dictionaries: [],
  octagram_models: [],
  user_entries: [],
  key_mapping_json: "[]",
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
      const storedSettings = JSON.parse(stored) as Record<string, unknown>;
      delete storedSettings.shortcut;
      delete storedSettings.active_pack;
      delete storedSettings.engine_status;
      delete storedSettings.tsf_status;
      const merged = { ...cloneDefault(), ...storedSettings } as SettingsState;
      if (!hasTauri || !merged.data_dir || merged.data_dir.includes("%LOCALAPPDATA%")) {
        merged.data_dir = previewDataDirectory;
      }
      merged.dictionaries = merged.dictionaries.filter((item) => item.id.startsWith("import-"));
      merged.user_entries = merged.user_entries.filter((entry) => !isDefaultDemoEntry(entry));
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
  engineStatus: EngineRuntimeStatus | null | undefined;
  refresh: () => Promise<void>;
  refreshEngineStatus: () => Promise<void>;
  restartEngine: () => Promise<void>;
  restartingEngine: boolean;
  update: (
    command: string,
    args: Record<string, unknown>,
    localApply: (draft: SettingsState) => void,
    message?: string,
  ) => Promise<void>;
  clearUserData: () => Promise<void>;
  exportUserData: () => Promise<void>;
  toast: { message: string; tone: ToastTone } | null;
  showToast: (message: string, tone?: ToastTone) => void;
};

const SettingsContext = createContext<SettingsContextValue | null>(null);

export function SettingsProvider({ children }: { children: ReactNode }) {
  const [settings, setSettings] = useState<SettingsState>(loadLocalSettings);
  const [activeSection, setActiveSection] = useState<SettingsSection>("overview");
  const [engineStatus, setEngineStatus] = useState<EngineRuntimeStatus | null | undefined>(hasTauri ? undefined : null);
  const [toast, setToast] = useState<{ message: string; tone: ToastTone } | null>(null);
  const toastTimer = useRef<number | undefined>(undefined);
  const statusInFlight = useRef(false);
  const restartInFlight = useRef(false);
  const [restartingEngine, setRestartingEngine] = useState(false);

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
        {
          request: {
            dictionary_ids: settings.dictionaries.filter((item) => item.enabled && item.id.startsWith("import-")).map((item) => item.id),
            default_dictionary_enabled: settings.default_dictionary_enabled,
            learning_enabled: settings.learning_enabled,
            max_correction_edits: settings.max_correction_edits,
            candidate_preference: settings.candidate_preference,
            user_context_weight_percent: settings.user_context_weight_percent,
            boundary_penalty_units: settings.boundary_penalty_units,
            log_level: settings.log_level,
            octagram_model_id: settings.octagram_models.find((item) => item.enabled)?.id ?? null,
          },
        },
        (message) => showToast(message, "error"),
      );
      if (!status) return;
      setEngineStatus(status);
      await refresh();
      showToast("引擎已重启");
    } finally {
      restartInFlight.current = false;
      setRestartingEngine(false);
    }
  }, [settings.dictionaries, settings.default_dictionary_enabled, settings.octagram_models, settings.learning_enabled, settings.max_correction_edits, settings.candidate_preference, settings.user_context_weight_percent, settings.boundary_penalty_units, settings.log_level, refresh, showToast]);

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
    await update("settings_reset_user_data", {}, (draft) => { draft.user_entries = []; }, "用户词典已清空");
  }, [update]);

  const exportUserData = useCallback(async () => {
    const payload = JSON.stringify({ format_version: 1, schema_version: 1, entries: settings.user_entries.map(({ code, text, frequency, updated }) => ({ code, text, frequency, last_used: Math.floor(Date.parse(updated) / 60_000) || 0, source: "dictionary" })), context_unigrams: [], context_bigrams: [] }, null, 2);
    downloadJson("yivacy-user-data.json", payload);
    showToast("用户数据已导出");
  }, [settings.user_entries, showToast]);

  const value = useMemo<SettingsContextValue>(
    () => ({ settings, activeSection, setActiveSection, engineStatus, refresh, refreshEngineStatus, restartEngine, restartingEngine, update, clearUserData, exportUserData, toast, showToast }),
    [settings, activeSection, engineStatus, refresh, refreshEngineStatus, restartEngine, restartingEngine, update, clearUserData, exportUserData, toast, showToast],
  );

  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}

export function useSettings(): SettingsContextValue {
  const value = useContext(SettingsContext);
  if (!value) throw new Error("useSettings must be used within a SettingsProvider");
  return value;
}
