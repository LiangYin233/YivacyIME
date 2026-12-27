import type {
  AbbreviationPresetId, CandidateActionKind, CandidateAppendEvent, CandidateIntent,
  CandidateMenuTarget, CandidateOverridePage, CandidateSnapshot, CandidateStateEvent,
  CandidateTagConfig, CandidateUiConfig, CandidateViewport, CandidateWindowLimits, ConfigIssue,
  EngineRuntimeStatus, ExtensionConfig, FuzzyPinyinConfig, GuideExternalLink, PagingShortcutId,
  SettingsSection, SettingsState, ToggleShortcutKeyId, UserDictionaryLayer,
  UserContextBigramPage, UserDataMergeReport, UserDictionaryPage, UserDictionarySort,
} from "./types";

type SettingsUpdate = Omit<SettingsState, "dictionaries">
  & Partial<Pick<SettingsState, "dictionaries">>;
type Command<Args, Result> = { args: Args; result: Result };

export type SettingsChange =
  | { type: "candidate_ui"; config: CandidateUiConfig }
  | { type: "learning"; enabled: boolean }
  | { type: "extensions"; extensions: ExtensionConfig }
  | { type: "candidate_tags"; candidate_tags: CandidateTagConfig }
  | { type: "log_level"; level: string }
  | { type: "toggle_shortcuts"; keys: ToggleShortcutKeyId[] }
  | { type: "paired_symbols"; enabled: boolean }
  | { type: "paging_shortcut"; id: PagingShortcutId; enabled: boolean }
  | { type: "abbreviation"; id: AbbreviationPresetId; enabled: boolean }
  | { type: "fuzzy_pinyin"; fuzzy_pinyin: FuzzyPinyinConfig }
  | { type: "import_dictionary"; paths: string[] }
  | { type: "remove_dictionary"; files: string[] }
  | { type: "rebuild_dictionary" }
  | { type: "import_octagram_model"; path: string }
  | { type: "remove_octagram_model" }
  | { type: "octagram_model_enabled"; enabled: boolean }
  | { type: "octagram_context"; enabled: boolean }
  | { type: "reranker"; enabled: boolean }
  | { type: "reranker_context"; enabled: boolean };

type SettingsCommands = {
  settings_get_state: Command<undefined, SettingsState>;
  settings_get_recovery_state: Command<undefined, ConfigIssue[]>;
  settings_restore_config: Command<{ file: ConfigIssue["file"] }, { backup_path: string | null; engine_applied: boolean }>;
  settings_window_visible: Command<undefined, boolean>;
  settings_get_engine_status: Command<undefined, EngineRuntimeStatus | null>;
  settings_restart_engine: Command<undefined, EngineRuntimeStatus>;
  settings_get_user_dictionary_page: Command<{ layer: UserDictionaryLayer; offset: number; pageSize: number; sort: UserDictionarySort; search: string }, UserDictionaryPage | null>;
  settings_delete_user_entry: Command<{ layer: UserDictionaryLayer; code: string; text: string }, boolean>;
  settings_clear_user_dictionary: Command<{ scope: UserDictionaryLayer | "context_bigram" | "all" }, boolean>;
  settings_get_candidate_override_page: Command<{ offset: number; pageSize: number }, CandidateOverridePage | null>;
  settings_clear_candidate_override: Command<{ code: string; text: string }, boolean>;
  settings_clear_all_candidate_overrides: Command<undefined, boolean>;
  settings_export_user_data: Command<{ path: string }, boolean>;
  settings_import_user_data: Command<{ path: string }, UserDataMergeReport>;
  settings_get_user_context_bigram_page: Command<{ offset: number; pageSize: number; sort: UserDictionarySort; search: string }, UserContextBigramPage | null>;
  settings_delete_user_context_bigram: Command<{ previousWord: string; nextWord: string }, boolean>;
  settings_open_data_directory: Command<undefined, string>;
  settings_open_guide_link: Command<{ link: GuideExternalLink }, null>;
  settings_take_pending_section: Command<undefined, SettingsSection | null>;
  candidate_get_ui_config: Command<undefined, CandidateUiConfig>;
  candidate_get_tags: Command<undefined, CandidateTagConfig>;
  settings_update: Command<{ change: SettingsChange }, SettingsUpdate>;
};

export type CandidateCommands = {
  candidate_select: { candidateId: number; snapshotRevision: number };
  candidate_menu_open: { target: CandidateMenuTarget };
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
  "candidate-ui-changed": CandidateUiConfig;
  "candidate-tags-changed": CandidateTagConfig;
  "candidate-menu-open": CandidateMenuTarget;
  "settings-navigate": SettingsSection;
  "settings-visibility": boolean;
};

export type SettingsCommand = keyof SettingsCommands;
export type CandidateCommand = keyof CandidateCommands;
export type CommandArgs<K extends SettingsCommand> = SettingsCommands[K]["args"];
export type CommandResult<K extends SettingsCommand> = SettingsCommands[K]["result"];
