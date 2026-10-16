import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { downloadJson, hasTauri, invokeSettings } from "../ipc";
import type {
  EngineRuntimeStatus,
  SettingsSection,
  SettingsState,
  UserDictionaryLayer,
  UserDictionaryPage,
} from "../types";

export const USER_DICTIONARY_PAGE_SIZE = 8;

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
  user_dictionary_counts: null,
  key_mapping_json: "[]",
};

function cloneDefault(): SettingsState {
  return structuredClone(defaultSettings);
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
      merged.user_dictionary_counts = null;
      return merged;
    }
  } catch {
    // Local preview can run with storage disabled.
  }
  return cloneDefault();
}

function persistSettings(settings: SettingsState) {
  try {
    localStorage.setItem("yivacy-settings", JSON.stringify({ ...settings, user_dictionary_counts: null }));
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
  getUserDictionaryPage: (layer: UserDictionaryLayer, offset: number) => Promise<UserDictionaryPage | null>;
  deleteUserDictionaryEntry: (layer: UserDictionaryLayer, code: string, text: string) => Promise<boolean>;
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

  const getUserDictionaryPage = useCallback(async (layer: UserDictionaryLayer, offset: number) => {
    const page = await invokeSettings<UserDictionaryPage>(
      "settings_get_user_dictionary_page",
      { layer, offset, pageSize: USER_DICTIONARY_PAGE_SIZE },
      (message) => showToast(message, "error"),
    );
    if (!page && !hasTauri) showToast("请在桌面应用中查看用户词典", "error");
    return page;
  }, [showToast]);

  const deleteUserDictionaryEntry = useCallback(async (
    layer: UserDictionaryLayer,
    code: string,
    text: string,
  ) => {
    const deleted = await invokeSettings<void>(
      "settings_delete_user_entry",
      { layer, code, text },
      (message) => showToast(message, "error"),
    );
    if (deleted === null) return false;
    await refresh();
    return true;
  }, [refresh, showToast]);

  const clearUserData = useCallback(async () => {
    if (!window.confirm("确定清空全部用户词条吗？此操作无法撤销。")) return;
    const cleared = await invokeSettings<void>(
      "settings_reset_user_data",
      { scope: "all" },
      (message) => showToast(message, "error"),
    );
    if (cleared === null) return;
    await refresh();
    showToast("用户词典已清空");
  }, [refresh, showToast]);

  const exportUserData = useCallback(async () => {
    const entries: Array<{
      layer: UserDictionaryLayer;
      code: string;
      text: string;
      reading: string[];
      frequency: number | null;
      last_sequence: number | null;
      source: "dictionary" | null;
    }> = [];
    for (const layer of ["permanent", "frequency"] as const) {
      const firstPage = await getUserDictionaryPage(layer, 0);
      if (!firstPage) return;
      const appendEntries = (page: UserDictionaryPage) => {
        entries.push(...page.entries.map((entry) => ({
          layer,
          code: entry.code,
          text: entry.text,
          reading: [],
          frequency: layer === "frequency" ? entry.frequency : null,
          last_sequence: layer === "frequency" ? 0 : null,
          source: layer === "frequency" ? "dictionary" as const : null,
        })));
      };
      appendEntries(firstPage);
      for (let offset = USER_DICTIONARY_PAGE_SIZE; offset < firstPage.total_count; offset += USER_DICTIONARY_PAGE_SIZE) {
        const page = await getUserDictionaryPage(layer, offset);
        if (!page) return;
        appendEntries(page);
      }
    }
    const payload = JSON.stringify({
      format_version: 4,
      schema_version: 4,
      event_sequence: 0,
      entries,
      context_unigrams: [],
      context_bigrams: [],
    }, null, 2);
    downloadJson("yivacy-user-data.json", payload);
    showToast("用户数据已导出");
  }, [getUserDictionaryPage, showToast]);

  const value = useMemo<SettingsContextValue>(
    () => ({ settings, activeSection, setActiveSection, engineStatus, refresh, refreshEngineStatus, restartEngine, restartingEngine, update, getUserDictionaryPage, deleteUserDictionaryEntry, clearUserData, exportUserData, toast, showToast }),
    [settings, activeSection, engineStatus, refresh, refreshEngineStatus, restartEngine, restartingEngine, update, getUserDictionaryPage, deleteUserDictionaryEntry, clearUserData, exportUserData, toast, showToast],
  );

  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}

export function useSettings(): SettingsContextValue {
  const value = useContext(SettingsContext);
  if (!value) throw new Error("useSettings must be used within a SettingsProvider");
  return value;
}
