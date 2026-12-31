import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { hasTauri, invokeSettings, subscribeEvent, trackSettingsRequest } from "../ipc";
import type { SettingsChange } from "../commands";
import { SettingsRecovery } from "./SettingsRecovery";
import { applySettingsTheme } from "./theme";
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

export type SettingsUpdateOptions = {
  /** Apply the patch immediately before the save settles (default: true for non-blocking changes). */
  optimistic?: boolean;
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
  update: (change: SettingsChange, message?: string, options?: SettingsUpdateOptions) => Promise<boolean>;
  runUserDataRestore: <T>(action: () => Promise<T>) => Promise<T>;
  toast: { message: string; tone: ToastTone } | null;
  showToast: (message: string, tone?: ToastTone) => void;
};

type PendingOptimisticChange = { id: number; change: SettingsChange };

function applyOptimisticChange(state: SettingsState, change: SettingsChange): SettingsState {
  switch (change.type) {
    case "ui":
      return {
        ...state,
        ...(change.candidate_ui !== undefined ? { candidate_ui: change.candidate_ui } : {}),
        ...(change.candidate_tags !== undefined ? { candidate_tags: change.candidate_tags } : {}),
        ...(change.settings_theme !== undefined ? { settings_theme: change.settings_theme } : {}),
      };
    case "runtime": {
      let next = state;
      if (change.extensions !== undefined) next = { ...next, extensions: change.extensions };
      if (change.log_level !== undefined) next = { ...next, log_level: change.log_level };
      if (change.toggle_shortcuts !== undefined) next = { ...next, toggle_input_shortcuts: change.toggle_shortcuts };
      if (change.paired_symbols !== undefined) next = { ...next, paired_symbols: change.paired_symbols };
      if (change.paging_shortcut !== undefined) {
        const { id, enabled } = change.paging_shortcut;
        const paging_shortcuts = enabled
          ? (next.paging_shortcuts.includes(id) ? next.paging_shortcuts : [...next.paging_shortcuts, id])
          : next.paging_shortcuts.filter((item) => item !== id);
        next = { ...next, paging_shortcuts };
      }
      return next;
    }
    case "engine": {
      let next = state;
      if (change.learning_enabled !== undefined) next = { ...next, learning_enabled: change.learning_enabled };
      if (change.octagram_context_enabled !== undefined) next = { ...next, octagram_context_enabled: change.octagram_context_enabled };
      if (change.reranker_enabled !== undefined) next = { ...next, reranker_enabled: change.reranker_enabled };
      if (change.reranker_context_enabled !== undefined) next = { ...next, reranker_context_enabled: change.reranker_context_enabled };
      if (change.abbreviation !== undefined) {
        next = change.abbreviation.id === "first_letter"
          ? { ...next, first_letter_abbreviation: change.abbreviation.enabled }
          : { ...next, retroflex_abbreviation: change.abbreviation.enabled };
      }
      if (change.fuzzy_pinyin !== undefined) next = { ...next, fuzzy_pinyin: change.fuzzy_pinyin };
      return next;
    }
    default:
      return state;
  }
}

function projectOptimistic(
  committed: SettingsState,
  pending: readonly PendingOptimisticChange[],
): SettingsState {
  return pending.reduce((state, entry) => applyOptimisticChange(state, entry.change), committed);
}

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
  const committedSettingsRef = useRef<SettingsState | null>(null);
  const pendingOptimisticRef = useRef<PendingOptimisticChange[]>([]);
  const optimisticSeq = useRef(0);
  const statusSeq = useRef(0);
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

  const readSettings = useCallback(async () => {
    let failure = "设置读取失败";
    const remote = await invokeSettings("settings_get_state", undefined, (message) => { failure = message; });
    if (remote) {
      committedSettingsRef.current = remote;
      setSettings(projectOptimistic(remote, pendingOptimisticRef.current));
      setLoadState({ kind: "ready" });
    } else {
      const issues = await invokeSettings("settings_get_recovery_state", undefined);
      setLoadState({ kind: "error", message: failure, issues: issues ?? [] });
    }
  }, []);

  const refresh = useCallback(() => enqueueSettings(readSettings), [enqueueSettings, readSettings]);

  const discardEngineStatus = useCallback(() => {
    statusSeq.current += 1;
  }, []);

  const refreshEngineStatus = useCallback(async () => {
    if (restartInFlight.current) return;
    const seq = ++statusSeq.current;
    const remote = await invokeSettings(
      "settings_get_engine_status",
      undefined,
      (message) => {
        if (seq === statusSeq.current) showToast(message, "error");
      },
    );
    if (seq === statusSeq.current && remote !== undefined) setEngineStatus(remote);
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
    (change, message, options) => {
      const operationBlocking = BLOCKING_CHANGES[change.type] ?? null;
      const optimistic = options?.optimistic !== false && !operationBlocking;
      const optimisticId = optimistic ? ++optimisticSeq.current : undefined;
      if (optimisticId !== undefined && committedSettingsRef.current !== null) {
        pendingOptimisticRef.current.push({ id: optimisticId, change });
        const nextOptimistic = projectOptimistic(committedSettingsRef.current, pendingOptimisticRef.current);
        setSettings(nextOptimistic);
        if (change.type === "ui" && change.settings_theme !== undefined) {
          applySettingsTheme(change.settings_theme);
        }
      }
      return enqueueSettings(async () => {
        if (operationBlocking) setBlocking(operationBlocking);
        try {
          let failure: string | undefined;
          const remote = await invokeSettings("settings_update", { change }, (error) => { failure = error; });
          if (optimisticId !== undefined) {
            pendingOptimisticRef.current = pendingOptimisticRef.current.filter((entry) => entry.id !== optimisticId);
          }
          if (!remote) {
            if (optimisticId !== undefined && committedSettingsRef.current !== null) {
              setSettings(projectOptimistic(committedSettingsRef.current, pendingOptimisticRef.current));
            }
            if (failure) showToast(failure, "error");
            return false;
          }
          const nextCommitted = committedSettingsRef.current === null
            ? null
            : { ...committedSettingsRef.current, ...remote };
          committedSettingsRef.current = nextCommitted;
          if (nextCommitted !== null) {
            setSettings(projectOptimistic(nextCommitted, pendingOptimisticRef.current));
          }
          switch (change.type) {
            case "ui":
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
    [enqueueSettings, showToast],
  );

  useEffect(() => { void refresh(); }, [refresh]);

  const activeSettingsTheme = settings?.settings_theme;
  useEffect(() => {
    if (activeSettingsTheme !== undefined) applySettingsTheme(activeSettingsTheme);
  }, [activeSettingsTheme]);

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
