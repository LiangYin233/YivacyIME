import type {
  AbbreviationPresetId, CandidateActionKind, CandidateAppendEvent, CandidateIntent,
  CandidateMenuTarget, CandidateOverridePage, CandidatePreferences, CandidateSnapshot,
  CandidateStateEvent, CandidateTagConfig, CandidateUiConfig, CandidateViewport,
  CandidateWindowLimits, ConfigIssue, EngineRuntimeStatus, ExtensionConfig, FuzzyPinyinConfig,
  GuideExternalLink, PagingShortcutId, SettingsSection, SettingsState, SettingsTheme, ToggleShortcutKeyId,
  UserContextBigramPage, UserDataMergeReport, UserDictionaryLayer, UserDictionaryPage,
  UserDictionarySort,
} from "./types";

type SettingsUpdate = Omit<SettingsState, "dictionaries">
  & Partial<Pick<SettingsState, "dictionaries">>;
type Command<Args, Result> = { args: Args; result: Result };

export type UiSettingsPatch = {
  candidate_ui?: CandidateUiConfig;
  candidate_tags?: CandidateTagConfig;
  settings_theme?: SettingsTheme;
};

export type RuntimeSettingsPatch = {
  extensions?: ExtensionConfig;
  log_level?: string;
  toggle_shortcuts?: ToggleShortcutKeyId[];
  paired_symbols?: boolean;
  paging_shortcut?: { id: PagingShortcutId; enabled: boolean };
};

export type EngineSettingsPatch = {
  learning_enabled?: boolean;
  octagram_context_enabled?: boolean;
  reranker_enabled?: boolean;
  reranker_context_enabled?: boolean;
  abbreviation?: { id: AbbreviationPresetId; enabled: boolean };
  fuzzy_pinyin?: FuzzyPinyinConfig;
};

export type SettingsChange =
  | ({ type: "ui" } & UiSettingsPatch)
  | ({ type: "runtime" } & RuntimeSettingsPatch)
  | ({ type: "engine" } & EngineSettingsPatch)
  | { type: "import_dictionary"; paths: string[] }
  | { type: "remove_dictionary"; files: string[] }
  | { type: "rebuild_dictionary" }
  | { type: "import_octagram_model"; path: string }
  | { type: "remove_octagram_model" }
  | { type: "octagram_model_enabled"; enabled: boolean };

export type UserDataRequest =
  | { op: "list_entries"; layer: UserDictionaryLayer; offset: number; page_size: number; sort: UserDictionarySort; search: string }
  | { op: "delete_entry"; layer: UserDictionaryLayer; code: string; text: string }
  | { op: "clear"; scope: UserDictionaryLayer | "context_bigram" | "all" }
  | { op: "list_bigrams"; offset: number; page_size: number; sort: UserDictionarySort; search: string }
  | { op: "delete_bigram"; previous_word: string; next_word: string }
  | { op: "list_overrides"; offset: number; page_size: number }
  | { op: "clear_override"; code: string; text: string }
  | { op: "clear_overrides" }
  | { op: "export_data"; path: string }
  | { op: "import_data"; path: string };

export type UserDataResponse =
  | { kind: "entries"; data: UserDictionaryPage }
  | { kind: "bigrams"; data: UserContextBigramPage }
  | { kind: "overrides"; data: CandidateOverridePage }
  | { kind: "imported"; data: UserDataMergeReport }
  | { kind: "ack" };

type SettingsCommands = {
  settings_get_state: Command<undefined, SettingsState>;
  settings_get_recovery_state: Command<undefined, ConfigIssue[]>;
  settings_restore_config: Command<{ file: ConfigIssue["file"] }, { backup_path: string | null; engine_applied: boolean }>;
  settings_get_engine_status: Command<undefined, EngineRuntimeStatus | null>;
  settings_restart_engine: Command<undefined, EngineRuntimeStatus>;
  settings_user_data: Command<{ request: UserDataRequest }, UserDataResponse | null>;
  settings_open_data_directory: Command<undefined, string>;
  settings_open_guide_link: Command<{ link: GuideExternalLink }, null>;
  settings_take_pending_section: Command<undefined, SettingsSection | null>;
  settings_update: Command<{ change: SettingsChange }, SettingsUpdate>;
};

export type CandidateCommands = {
  candidate_popup_cursor: { pointer: boolean };
  candidate_select: { candidateId: number; snapshotRevision: number };
  candidate_menu_open: { candidateId: number; snapshotRevision: number; anchorX: number; anchorY: number };
  candidate_menu_ready: undefined;
  candidate_menu_size: { menuId: number; width: number; height: number };
  candidate_action: { candidateId: number; snapshotRevision: number; action: CandidateActionKind };
  candidate_viewport: { viewport: CandidateViewport };
  candidate_finish_exit: { generation: number };
};

type PopupPointer = { kind: "move" | "down" | "up" | "leave"; x: number; y: number };

export type TauriEvents = {
  "candidate-pointer": PopupPointer;
  "candidate-menu-pointer": PopupPointer;
  "candidate-snapshot": CandidateSnapshot;
  "candidate-append": CandidateAppendEvent;
  "candidate-state": CandidateStateEvent;
  "candidate-intent": CandidateIntent;
  "candidate-display-changed": CandidateWindowLimits | null;
  "candidate-preferences-changed": CandidatePreferences;
  "candidate-menu-open": CandidateMenuTarget;
  "settings-navigate": SettingsSection;
};

export type SettingsCommand = keyof SettingsCommands;
export type CandidateCommand = keyof CandidateCommands;
export type CommandArgs<K extends SettingsCommand> = SettingsCommands[K]["args"];
export type CommandResult<K extends SettingsCommand> = SettingsCommands[K]["result"];
