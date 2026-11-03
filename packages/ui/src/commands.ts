import type {
  AbbreviationPresetId, CandidateUiConfig, ConfigIssue, EngineRuntimeStatus, ExtensionConfig,
  PagingShortcutId, SettingsState, ToggleShortcutKeyId, UserDictionaryCounts,
  UserDictionaryLayer, UserDictionaryPage,
} from "./types";

type SettingsSnapshot = Omit<SettingsState, "user_dictionary_counts">;
type SettingsUpdate = Omit<SettingsSnapshot, "dictionaries" | "octagram_models">
  & Partial<Pick<SettingsSnapshot, "dictionaries" | "octagram_models">>;
type Command<Args, Result> = { args: Args; result: Result };

export type SettingsChange =
  | { type: "candidate_ui"; config: CandidateUiConfig }
  | { type: "learning"; enabled: boolean }
  | { type: "extensions"; extensions: ExtensionConfig }
  | { type: "max_correction_edits"; max_correction_edits: number }
  | { type: "log_level"; level: string }
  | { type: "toggle_shortcuts"; keys: ToggleShortcutKeyId[] }
  | { type: "paging_shortcut"; id: PagingShortcutId; enabled: boolean }
  | { type: "abbreviation"; id: AbbreviationPresetId; enabled: boolean }
  | { type: "reset_key_mappings" }
  | { type: "import_dictionary"; path: string }
  | { type: "remove_dictionary"; id: string }
  | { type: "dictionary_enabled"; id: string; enabled: boolean }
  | { type: "import_octagram_model"; path: string }
  | { type: "remove_octagram_model"; id: string }
  | { type: "octagram_model_enabled"; id: string; enabled: boolean };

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
  settings_update: Command<{ change: SettingsChange }, SettingsUpdate>;
};

export type SettingsCommand = keyof SettingsCommands;
export type CommandArgs<K extends SettingsCommand> = SettingsCommands[K]["args"];
export type CommandResult<K extends SettingsCommand> = SettingsCommands[K]["result"];
