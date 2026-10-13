export type ScreenRect = { left: number; top: number; right: number; bottom: number };

export type CandidateItem = { id: number; ordinal: number; text: string; annotation?: string | null };

/**
 * One composition revision. `candidates` is the full ordered result set: the
 * window measures the rows and decides the page breaks and the highlight.
 */
export type CandidateSnapshot = {
  protocol_version: number;
  revision: number;
  visible: boolean;
  selectable: boolean;
  anchor: ScreenRect;
  candidates: CandidateItem[];
};

/** One navigation key the bridge forwards; the window owns the page breaks. */
export type CandidateNav = { move: { delta: number } } | { page: { delta: number } };

export type CandidateIntent = {
  revision: number;
  navigation_id: number;
  nav: CandidateNav;
};

/** The page and highlight the window currently shows, reported for key routing. */
export type CandidateViewport = {
  revision: number;
  navigation_id: number;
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

export type OctagramModelItem = {
  id: string;
  name: string;
  bytes: number;
  sha256: string;
  enabled: boolean;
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
  learning_enabled: boolean;
  max_correction_edits: number;
  data_dir: string;
  log_level: string;
  dictionaries: DictionaryItem[];
  octagram_models: OctagramModelItem[];
  user_entries: UserEntry[];
};

export type SettingsSection = "overview" | "dictionaries" | "octagram" | "user" | "system";
