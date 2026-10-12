export type ScreenRect = { left: number; top: number; right: number; bottom: number };

export type CandidateItem = { id: number; ordinal: number; text: string; annotation?: string | null };

/**
 * One composition revision. `candidates` is the full ordered result set: the
 * window measures the rows and decides the page breaks and the highlight.
 */
export type CandidateSnapshot = {
  protocol_version: number;
  context_id: string;
  revision: number;
  visible: boolean;
  anchor: ScreenRect;
  candidates: CandidateItem[];
};

/** One navigation key the bridge forwards; the window owns the page breaks. */
export type CandidateNav = { move: { delta: number } } | { page: { delta: number } };

export type CandidateIntent = {
  context_id: string;
  revision: number;
  nav: CandidateNav;
};

/** The page and highlight the window currently shows, reported for key routing. */
export type CandidateViewport = {
  context_id: string;
  revision: number;
  page_index: number;
  page_count: number;
  visible_ids: number[];
  selected_id?: number | null;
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

export type EngineRuntimeStatus = {
  engine_build: string;
  config_generation: number;
  dictionary_size: number;
  session_count: number;
};

export type SettingsState = {
  profile_id: string;
  shortcut: string;
  learning_enabled: boolean;
  data_dir: string;
  log_level: string;
  dictionaries: DictionaryItem[];
  user_entries: UserEntry[];
};

export type SettingsSection = "overview" | "dictionaries" | "user" | "system";
