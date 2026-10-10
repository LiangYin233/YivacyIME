export type ScreenRect = { left: number; top: number; right: number; bottom: number };

export type CandidateItem = { id: number; ordinal: number; text: string; annotation?: string | null };

export type CandidateSnapshot = {
  protocol_version: number;
  context_id: string;
  revision: number;
  visible: boolean;
  page_index: number;
  page_count: number;
  selected_candidate_id?: number | null;
  anchor: ScreenRect;
  candidates: CandidateItem[];
};

export type DictionaryItem = {
  id: string;
  name: string;
  entries: number;
  hash: string;
  license: string;
  enabled: boolean;
  source: string;
};

export type UserEntry = { id: string; text: string; code: string; frequency: number; updated: string };

export type SettingsState = {
  profile_id: string;
  shortcut: string;
  learning_enabled: boolean;
  data_dir: string;
  log_level: string;
  active_pack: string;
  engine_status: string;
  tsf_status: string;
  dictionaries: DictionaryItem[];
  user_entries: UserEntry[];
};

export type SettingsSection = "overview" | "dictionaries" | "user" | "system";
