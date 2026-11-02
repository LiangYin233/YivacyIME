import type {
  AbbreviationPresetId, CandidateUiConfig, ConfigIssue, EngineRuntimeStatus, ExtensionConfig,
  PagingShortcutId, SettingsState, ToggleShortcutKeyId, UserDictionaryCounts,
  UserDictionaryLayer, UserDictionaryPage,
} from "./types";

type SettingsSnapshot = Omit<SettingsState, "user_dictionary_counts">;
type SettingsUpdate = Omit<SettingsSnapshot, "dictionaries" | "octagram_models">
  & Partial<Pick<SettingsSnapshot, "dictionaries" | "octagram_models">>;
type Command<Args, Result> = { args: Args; result: Result };

export type SettingsCommands = {
  settings_get_state: Command<undefined, SettingsSnapshot>;
  settings_get_recovery_state: Command<undefined, ConfigIssue[]>;
  settings_restore_config: Command<{ file: ConfigIssue["file"] }, { backup_path: string | null; engine_applied: boolean }>;
  settings_get_engine_status: Command<undefined, EngineRuntimeStatus | null>;
  settings_restart_engine: Command<undefined, EngineRuntimeStatus>;
  settings_get_user_dictionary_counts: Command<undefined, UserDictionaryCounts | null>;
  settings_get_user_dictionary_page: Command<{ layer: UserDictionaryLayer; offset: number; pageSize: number }, UserDictionaryPage>;
  settings_delete_user_entry: Command<{ layer: UserDictionaryLayer; code: string; text: string }, boolean>;
  settings_clear_user_dictionary: Command<{ scope: UserDictionaryLayer | "all" }, boolean>;
  settings_export_user_data: Command<{ path: string }, boolean>;
  settings_reset_application_data: Command<undefined, boolean>;
  settings_open_data_directory: Command<undefined, string>;
  candidate_get_ui_config: Command<undefined, CandidateUiConfig>;
  settings_set_candidate_ui: Command<{ config: CandidateUiConfig }, SettingsUpdate>;
  settings_set_learning: Command<{ enabled: boolean }, SettingsUpdate>;
  settings_set_extensions: Command<{ extensions: ExtensionConfig }, SettingsUpdate>;
  settings_set_max_correction_edits: Command<{ maxCorrectionEdits: number }, SettingsUpdate>;
  settings_set_log_level: Command<{ level: string }, SettingsUpdate>;
  settings_set_toggle_shortcuts: Command<{ keys: ToggleShortcutKeyId[] }, SettingsUpdate>;
  settings_set_paging_shortcut: Command<{ id: PagingShortcutId; enabled: boolean }, SettingsUpdate>;
  settings_set_abbreviation: Command<{ id: AbbreviationPresetId; enabled: boolean }, SettingsUpdate>;
  settings_reset_key_mappings: Command<undefined, SettingsUpdate>;
  settings_import_dictionary: Command<{ path: string }, SettingsUpdate>;
  settings_remove_dictionary: Command<{ id: string }, SettingsUpdate>;
  settings_set_dictionary_enabled: Command<{ id: string; enabled: boolean }, SettingsUpdate>;
  settings_import_octagram_model: Command<{ path: string }, SettingsUpdate>;
  settings_remove_octagram_model: Command<{ id: string }, SettingsUpdate>;
  settings_set_octagram_model_enabled: Command<{ id: string; enabled: boolean }, SettingsUpdate>;
};

export type SettingsCommand = keyof SettingsCommands;
export type CommandArgs<K extends SettingsCommand> = SettingsCommands[K]["args"];
export type CommandResult<K extends SettingsCommand> = SettingsCommands[K]["result"];
export type SettingsUpdateCommand = Extract<SettingsCommand,
  `settings_set_${string}` | `settings_import_${string}` | `settings_remove_${string}` | "settings_reset_key_mappings">;
