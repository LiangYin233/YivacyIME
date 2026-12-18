import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { CommandArgs, CommandResult, SettingsCommand } from "./commands";
import { MAX_DICTIONARY_SOURCE_MIB } from "./runtimeContracts";
import type {
  CandidateActionKind,
  CandidateAppendEvent,
  CandidateIntent,
  CandidateMenuTarget,
  CandidateSnapshot,
  CandidateStateEvent,
  CandidateTagConfig,
  CandidateUiConfig,
  CandidateViewport,
  CandidateWindowLimits,
  SettingsSection,
} from "./types";

/** True when the page runs inside the Tauri window rather than a plain browser. */
export const hasTauri = "__TAURI_INTERNALS__" in window;

function uiDebug(message: string) {
  try {
    console.debug(`[yivacy-candidate] ${message}`);
  } catch {
    /* restricted WebView */
  }
}

/**
 * Calls a Tauri settings command and reports failures through `onError`.
 * Returns `undefined` outside Tauri or on failure. A successful `null` result
 * represents an offline engine.
 */
function friendlyErrorCode(code: string): string {
  const dictionaryMessages: Record<string, string> = {
    dictionary_already_exists: "词库文件已存在",
    dictionary_not_found: "词库文件不存在",
    invalid_dictionary_file: "词库文件名无效",
    invalid_dictionary_source: "词库源文件无法解析",
    dictionary_build_failed: "词库构建失败",
    dictionary_write_failed: "词库写入失败",
    dictionary_restore_failed: "部分词库未能还原，请检查数据目录下的 dictionary/removed-* 文件夹",
    dictionary_removed_manifest_failed: "词库已移除，但清单写入失败，请重新生成词库缓存",
    dictionary_removed_cleanup_failed: "词库已移除，但原文件未完全清理，请检查数据目录下的 dictionary/removed-* 文件夹",
    dictionary_removed_refresh_failed: "词库已移除，但设置读取失败，请刷新设置",
    dictionary_removed_restart_failed: "词库已移除，但引擎重启失败，请手动重启引擎",
    dictionary_builder_unavailable: "找不到词库构建工具",
    dictionary_file_too_large: `词库文件为空或超过 ${MAX_DICTIONARY_SOURCE_MIB} MB`,
    dictionary_file_unavailable: "无法读取词库文件",
    dictionary_file_read_failed: "无法读取词库文件",
    runtime_dictionary_unavailable: "词库缓存不可用，请重新生成",
    user_data_import_task_failed: "无法恢复用户数据，请重试",
    user_data_export_task_failed: "无法备份用户数据，请重试",
    user_data_import_4001: "备份文件或记录数量超出限制，文件最大为 256 MiB",
    user_data_import_4004: "无法读取备份或写入用户数据，请检查文件路径和权限",
    user_data_import_4005: "无法解析用户数据，请选择有效的 JSON 备份文件",
    user_data_import_5001: "引擎无法合并用户数据",
    user_context_bigram_page_task_failed: "无法读取上下文搭配",
    user_context_bigram_delete_task_failed: "无法删除上下文搭配",
    user_context_bigram_4004: "无法读取上下文搭配",
    user_context_bigram_5001: "引擎无法处理上下文搭配",
    user_dictionary_4001: "用户数据操作超出资源限制",
    user_dictionary_4004: "无法读写用户数据，请检查文件路径和权限",
    user_dictionary_4005: "无法解析用户数据",
    user_dictionary_5001: "引擎无法处理用户词典",
    open_guide_link_failed: "无法在默认浏览器中打开链接",
    open_guide_link_unsupported: "当前平台不支持打开外部链接",
  };
  return dictionaryMessages[code] ?? code;
}

function formatInvokeError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (error && typeof error === "object") {
    if ("code" in error && typeof error.code === "string") return friendlyErrorCode(error.code);
    if ("message" in error && typeof error.message === "string") return error.message;
    try {
      return JSON.stringify(error) ?? String(error);
    } catch {
      return String(error);
    }
  }
  return String(error);
}

export async function invokeSettings<K extends SettingsCommand>(
  command: K,
  args: NoInfer<CommandArgs<K>>,
  onError?: (message: string) => void,
): Promise<CommandResult<K> | undefined> {
  if (!hasTauri) {
    if (!import.meta.env.DEV) return undefined;
    const { invokePreviewSettings } = await import("./settings/previewData");
    return invokePreviewSettings(command, args);
  }
  try {
    return await invoke<CommandResult<K>>(command, args);
  } catch (error) {
    const committed = error && typeof error === "object" && "code" in error
      && typeof error.code === "string" && error.code.startsWith("dictionary_removed_");
    onError?.(committed ? formatInvokeError(error) : `操作失败：${formatInvokeError(error)}`);
    return undefined;
  }
}

export function selectCandidate(candidateId: number, snapshotRevision: number | undefined) {
  if (hasTauri && snapshotRevision !== undefined) {
    void invoke("candidate_select", { candidateId, snapshotRevision })
      .catch((error) => uiDebug(`candidate select failed: ${String(error)}`));
  }
}

/** Opens the standalone menu window on the candidate the pointer rests on. */
export function openCandidateMenu(target: CandidateMenuTarget) {
  if (hasTauri) {
    void invoke("candidate_menu_open", { target })
      .catch((error) => uiDebug(`candidate menu open failed: ${String(error)}`));
  }
}

/** Releases the native pending target after the menu listener is installed. */
export function reportCandidateMenuReady() {
  if (hasTauri) {
    void invoke("candidate_menu_ready")
      .catch((error) => uiDebug(`candidate menu ready failed: ${String(error)}`));
  }
}

/** Reports the measured menu size so the native window can be placed and shown. */
export function reportCandidateMenuSize(menuId: number, width: number, height: number) {
  if (hasTauri) {
    void invoke("candidate_menu_size", { menuId, width, height })
      .catch((error) => uiDebug(`candidate menu size failed: ${String(error)}`));
  }
}

/** Applies one user action to a displayed candidate; the new list arrives as a snapshot. */
export function candidateAction(
  candidateId: number,
  snapshotRevision: number,
  action: CandidateActionKind,
) {
  if (hasTauri) {
    void invoke("candidate_action", { candidateId, snapshotRevision, action })
      .catch((error) => uiDebug(`candidate action failed: ${String(error)}`));
  }
}

/** Reports the page and highlight the window shows, for the bridge's key path. */
export function sendViewport(viewport: CandidateViewport) {
  if (hasTauri) {
    void invoke("candidate_viewport", { viewport }).catch((error) => uiDebug(`candidate viewport failed: ${String(error)}`));
  }
}

/**
 * Subscribes to navigation intents the bridge forwards. Returns an unsubscribe
 * function.
 */
export function subscribeCandidateIntent(handler: (intent: CandidateIntent) => void): () => void {
  return subscribeEvent("candidate-intent", handler);
}

export function subscribeCandidateDisplayChanged(handler: (limits: CandidateWindowLimits | null) => void): () => void {
  return subscribeEvent("candidate-display-changed", handler);
}

export function subscribeSettingsNavigate(handler: (section: SettingsSection) => void): () => void {
  return subscribeEvent("settings-navigate", handler);
}

/**
 * Subscribes to saved candidate appearance changes. `onReady` runs once the
 * listener is registered, so the caller can read the saved value afterwards
 * without racing a change that lands during registration.
 */
export function subscribeCandidateUiChanged(
  handler: (config: CandidateUiConfig) => void,
  options?: SubscribeEventOptions,
): () => void {
  return subscribeEvent("candidate-ui-changed", handler, options);
}

/** Subscribes to saved candidate tag changes. `onReady` runs once registered. */
export function subscribeCandidateTagsChanged(
  handler: (tags: CandidateTagConfig) => void,
  options?: SubscribeEventOptions,
): () => void {
  return subscribeEvent("candidate-tags-changed", handler, options);
}

export type SubscribeEventOptions = {
  /** Runs once the native listener is registered, or immediately without a Tauri host. */
  onReady?: () => void;
  /** Reports a listener registration failure. Defaults to a debug log. */
  onError?: (error: unknown) => void;
};

/**
 * Subscribes to one Tauri event and returns its synchronous unsubscribe.
 *
 * A registration that resolves after unsubscribe is released immediately, and
 * the handler is never called after unsubscribe.
 */
export function subscribeEvent<T>(
  name: string,
  handler: (payload: T) => void,
  { onReady, onError }: SubscribeEventOptions = {},
): () => void {
  if (!hasTauri) {
    onReady?.();
    return () => {};
  }
  let unlisten: (() => void) | undefined;
  let disposed = false;
  void listen<T>(name, (event) => {
    if (!disposed) handler(event.payload);
  })
    .then((dispose) => {
      if (disposed) dispose();
      else {
        unlisten = dispose;
        onReady?.();
      }
    })
    .catch((error) => {
      if (disposed) return;
      if (onError) onError(error);
      else uiDebug(`${name} listener failed: ${String(error)}`);
    });
  return () => {
    disposed = true;
    unlisten?.();
  };
}

export function syncCandidateContentSize(
  width: number,
  height: number,
  snapshot: CandidateSnapshot,
): Promise<boolean> {
  if (!hasTauri) return Promise.resolve(false);
  return invoke<boolean>("candidate_content_size", {
    width: Math.ceil(width),
    height: Math.ceil(height),
    revision: snapshot.native_revision,
  })
    .catch((error) => {
      uiDebug(`candidate resize failed: ${String(error)}`);
      return false;
    });
}

/** Whether the saved log level asked for window timing marks. */
let timingEnabled = false;

/** Starts the one-time query that gates the timing marks sent from this window. */
export function watchCandidateTiming() {
  if (!hasTauri) return;
  void invoke<boolean>("candidate_timing_enabled")
    .then((enabled) => { timingEnabled = enabled; })
    .catch((error) => uiDebug(`candidate timing query failed: ${String(error)}`));
}

/** Records one window timing mark beside the native log lines of that revision. */
export function sendCandidateTimingMark(mark: string, revision: number | undefined) {
  if (!timingEnabled || revision === undefined) return;
  void invoke("candidate_timing_mark", { mark, nativeRevision: revision })
    .catch((error) => uiDebug(`candidate timing mark failed: ${String(error)}`));
}

/**
 * Subscribes to candidate snapshots: the Tauri event plus the initial fetch
 * inside the window, or the `window.message` channel used by the browser
 * preview. Returns an unsubscribe function.
 *
 * Every snapshot is delivered as it arrives. The channel is one ordered
 * connection with a single writer, so snapshots are applied in arrival order.
 * The surface waits for a nonempty, measured page before requesting display.
 */
export function subscribeCandidate(handler: (snapshot: CandidateSnapshot) => void): () => void {
  let receivedSnapshotEvent = false;
  let disposed = false;

  const onMessage = (event: MessageEvent) => {
    if (event.data?.channel === "yivacy-candidate" && event.data.type === "snapshot") {
      handler(event.data.snapshot as CandidateSnapshot);
    }
  };
  window.addEventListener("message", onMessage);

  const unsubscribe = subscribeEvent<CandidateSnapshot>(
    "candidate-snapshot",
    (snapshot) => {
      receivedSnapshotEvent = true;
      handler(snapshot);
    },
    { onReady: () => uiDebug("candidate-snapshot listener ready") },
  );
  if (hasTauri) {
    void invoke<CandidateSnapshot | null>("get_candidate_snapshot")
      .then((snapshot) => {
        if (!disposed && snapshot && !receivedSnapshotEvent) handler(snapshot);
      })
      .catch((error) => uiDebug(`initial snapshot failed: ${String(error)}`));
  }

  return () => {
    disposed = true;
    window.removeEventListener("message", onMessage);
    unsubscribe();
  };
}

export function subscribeCandidateAppend(handler: (payload: CandidateAppendEvent) => void): () => void {
  return subscribeEvent("candidate-append", handler);
}

export function subscribeCandidateState(handler: (payload: CandidateStateEvent) => void): () => void {
  return subscribeEvent("candidate-state", handler);
}

/** Finish only the native hide transition that produced this event. */
export function finishCandidateExit(generation: number) {
  if (hasTauri) void invoke("candidate_finish_exit", { generation })
    .catch((error) => uiDebug(`candidate exit failed: ${String(error)}`));
}
