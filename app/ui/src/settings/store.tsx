import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { hasTauri, invokeSettings, subscribeEvent, trackSettingsRequest } from "../ipc";
import type { SettingsChange } from "../commands";
import { SettingsRecovery } from "./SettingsRecovery";
import type { CandidateUiConfig, ConfigIssue, EngineRuntimeStatus, SettingsSection, SettingsState } from "../types";

type ToastTone = "success" | "error";

/** A settings operation that blocks interaction; the shell stays inert while it runs. */
type BlockingOperation = { title: string; description: string; restart: boolean };

const BLOCKING_CHANGES: Partial<Record<SettingsChange["type"], BlockingOperation>> = {
  import_dictionary: { title: "正在导入词库", description: "正在解析词库并重新生成缓存，请稍候。", restart: false },
  remove_dictionary: { title: "正在移除词库", description: "正在使用剩余词库重新生成缓存，请稍候。", restart: false },
  rebuild_dictionary: { title: "正在重新生成词库", description: "正在解析词库并重新生成缓存，请稍候。", restart: false },
  import_octagram_model: { title: "正在导入 Octagram 模型", description: "正在校验并导入模型，请稍候。", restart: false },
  octagram_model_enabled: { title: "正在更新 Octagram 模型", description: "正在更新模型状态，请稍候。", restart: false },
  remove_octagram_model: { title: "正在移除 Octagram 模型", description: "正在暂停引擎并移除模型，请稍候。", restart: false },
};

export type SettingsContextValue = {
  settings: SettingsState;
  appearanceDraft: CandidateUiConfig | null;
  setAppearanceDraft: (draft: CandidateUiConfig | null) => void;
  restartPending: boolean;
  activeSection: SettingsSection;
  setActiveSection: (section: SettingsSection) => void;
  engineStatus: EngineRuntimeStatus | null | undefined;
  engineGeneration: number;
  refresh: () => Promise<void>;
  refreshEngineStatus: () => Promise<void>;
  discardEngineStatus: () => void;
  restartEngine: () => Promise<void>;
  blocking: BlockingOperation | null;
  update: (change: SettingsChange, message?: string) => Promise<boolean>;
  runUserDataRestore: <T>(action: () => Promise<T>) => Promise<T>;
  toast: { message: string; tone: ToastTone } | null;
  showToast: (message: string, tone?: ToastTone) => void;
};

const SettingsContext = createContext<SettingsContextValue | null>(null);

export function SettingsProvider({ children }: { children: ReactNode }) {
  const [loadState, setLoadState] = useState<
    { kind: "loading" } | { kind: "ready" } | { kind: "error"; message: string; issues: ConfigIssue[] }
  >(() => ({ kind: "loading" }));
  const [settings, setSettings] = useState<SettingsState | null>(null);
  const [appearanceDraft, setAppearanceDraft] = useState<CandidateUiConfig | null>(null);
  const [restartPending, setRestartPending] = useState(false);
  const [activeSection, setActiveSection] = useState<SettingsSection>(() => (
    typeof window !== "undefined" && new URLSearchParams(window.location.search).has("guide")
      ? "guide"
      : "overview"
  ));
  const [engineStatus, setEngineStatus] = useState<EngineRuntimeStatus | null | undefined>(undefined);
  const [engineGeneration, setEngineGeneration] = useState(0);
  const [toast, setToast] = useState<{ message: string; tone: ToastTone } | null>(null);
  const toastTimer = useRef<number | undefined>(undefined);
  const settingsQueue = useRef(Promise.resolve());
  const statusInFlight = useRef<{ stale: boolean; refresh: boolean } | null>(null);
  const restartInFlight = useRef(false);
  const [blocking, setBlocking] = useState<BlockingOperation | null>(null);

  useEffect(() => () => window.clearTimeout(toastTimer.current), []);

  const showToast = useCallback((message: string, tone: ToastTone = "success") => {
    setToast({ message, tone });
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), 3200);
  }, []);

  const enqueueSettings = useCallback(<T,>(operation: () => Promise<T>): Promise<T> => {
    // Closing must include work that has not reached its first IPC call yet.
    const result = trackSettingsRequest(settingsQueue.current.then(operation));
    settingsQueue.current = result.then(() => undefined, () => undefined);
    return result;
  }, []);

  const runUserDataRestore: SettingsContextValue["runUserDataRestore"] = useCallback(
    (action) => enqueueSettings(async () => {
      setBlocking({ title: "恢复用户数据", description: "正在恢复用户数据，请稍候。", restart: false });
      try {
        return await action();
      } finally {
        setBlocking(null);
      }
    }),
    [enqueueSettings],
  );

  const readSettings = useCallback(async (previousError?: string) => {
    let failure = "设置读取失败";
    const remote = await invokeSettings("settings_get_state", undefined, (message) => { failure = message; });
    if (remote) {
      setSettings(remote);
      setLoadState({ kind: "ready" });
    } else {
      const issues = await invokeSettings("settings_get_recovery_state", undefined);
      const message = previousError ? `${previousError}；${failure}` : failure;
      setLoadState({ kind: "error", message, issues: issues ?? [] });
    }
  }, []);

  const refresh = useCallback(() => enqueueSettings(readSettings), [enqueueSettings, readSettings]);

  const discardEngineStatus = useCallback(() => {
    const pending = statusInFlight.current;
    if (pending) {
      pending.stale = true;
      pending.refresh = false;
    }
  }, []);

  const refreshEngineStatus = useCallback(async function poll() {
    if (restartInFlight.current) return;
    const pending = statusInFlight.current;
    if (pending) {
      // Reopening during a stale poll queues one fresh read, never two concurrent reads.
      if (pending.stale) pending.refresh = true;
      return;
    }
    const request = { stale: false, refresh: false };
    statusInFlight.current = request;
    try {
      const remote = await invokeSettings(
        "settings_get_engine_status",
        undefined,
        (message) => {
          if (!request.stale) showToast(message, "error");
        },
      );
      if (!request.stale && remote !== undefined) setEngineStatus(remote);
    } finally {
      statusInFlight.current = null;
      if (request.refresh) void poll();
    }
  }, [showToast]);

  const restartEngine = useCallback(async () => {
    if (!hasTauri) {
      showToast("请在桌面应用中重启引擎", "error");
      return;
    }
    if (restartInFlight.current) return;
    discardEngineStatus();
    restartInFlight.current = true;
    try {
      await enqueueSettings(async () => {
        setBlocking({ title: "正在重启引擎", description: "正在重新加载引擎配置和词库，请稍候。", restart: true });
        try {
          const status = await invokeSettings(
            "settings_restart_engine",
            undefined,
            (message) => showToast(message, "error"),
          );
          if (!status) return;
          setRestartPending(false);
          setEngineStatus(status);
          await readSettings();
          setEngineGeneration((generation) => generation + 1);
          showToast("引擎已重启");
        } finally {
          setBlocking(null);
        }
      });
    } finally {
      restartInFlight.current = false;
    }
  }, [discardEngineStatus, enqueueSettings, readSettings, showToast]);

  const update = useCallback<SettingsContextValue["update"]>(
    (change, message) => {
      const operationBlocking = BLOCKING_CHANGES[change.type] ?? null;
      return enqueueSettings(async () => {
        if (operationBlocking) setBlocking(operationBlocking);
        try {
          let failure: string | undefined;
          const remote = await invokeSettings("settings_update", { change }, (error) => { failure = error; });
          if (!remote) {
            // The cache may already be live even if the manifest or restart failed.
            if (change.type === "remove_dictionary") await readSettings(failure);
            if (failure) showToast(failure, "error");
            return false;
          }
          setSettings((current) => current === null ? current : ({ ...current, ...remote }));
          switch (change.type) {
            case "candidate_ui":
            case "candidate_tags":
              break;
            case "import_dictionary":
            case "remove_dictionary":
            case "rebuild_dictionary":
            case "remove_octagram_model":
              setRestartPending(false);
              break;
            default:
              setRestartPending(true);
          }
          if (message) showToast(message);
          return true;
        } finally {
          if (operationBlocking) setBlocking(null);
        }
      });
    },
    [enqueueSettings, readSettings, showToast],
  );

  useEffect(() => { void refresh(); }, [refresh]);

  useEffect(() => {
    let active = true;
    const unlisten = subscribeEvent("settings-navigate", (section) => {
      if (!active) return;
      setActiveSection(section);
      void invokeSettings("settings_take_pending_section", undefined);
    });
    void invokeSettings("settings_take_pending_section", undefined).then((pending) => {
      if (active && pending) setActiveSection(pending);
    });
    return () => {
      active = false;
      unlisten();
    };
  }, []);

  const value = useMemo<SettingsContextValue | null>(
    () => settings
      ? {
          settings,
          appearanceDraft,
          setAppearanceDraft,
          restartPending,
          activeSection,
          setActiveSection,
          engineStatus,
          engineGeneration,
          refresh,
          refreshEngineStatus,
          discardEngineStatus,
          restartEngine,
          blocking,
          update,
          runUserDataRestore,
          toast,
          showToast,
        }
      : null,
    [
      settings,
      appearanceDraft,
      restartPending,
      activeSection,
      engineStatus,
      engineGeneration,
      refresh,
      refreshEngineStatus,
      discardEngineStatus,
      restartEngine,
      blocking,
      update,
      runUserDataRestore,
      toast,
      showToast,
    ],
  );

  if (loadState.kind === "error") return <SettingsRecovery message={loadState.message} issues={loadState.issues} retry={refresh} />;
  return loadState.kind === "ready" && value ? <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider> : <p role="status">正在读取设置…</p>;
}

export function useSettings(): SettingsContextValue {
  const value = useContext(SettingsContext);
  if (!value) throw new Error("useSettings must be used within a SettingsProvider");
  return value;
}
