import type { CandidateThemeId } from "./themes";

export type ScreenRect = { left: number; top: number; right: number; bottom: number };

export type CandidateItem = {
  id: number;
  ordinal: number;
  text: string;
  annotation?: string | null;
};

/**
 * Current composition. `candidates` is the full ordered result set: the
 * window measures the rows and decides the page breaks and the highlight.
 */
export type CandidateSnapshot = {
  native_revision?: number;
  selected_id: number | null;
  visible: boolean;
  selectable: boolean;
  anchor: ScreenRect;
  candidates: CandidateItem[];
};

export type CandidateStateUpdate = {
  visible: boolean;
  selectable: boolean;
  anchor: ScreenRect;
};

/** Maximum candidate window dimensions allowed by the anchor display's work area. */
export type CandidateWindowLimits = {
  displayBounds?: ScreenRect;
  maxWindowWidth: number;
  maxWindowHeight: number;
};

/** One navigation key the bridge forwards; the window owns the page breaks. */
export type CandidateNav = { move: { delta: number } } | { page: { delta: number } };

export type CandidateIntent = {
  navigation_id: number;
  nav: CandidateNav;
};

/** The page and highlight the window currently shows, reported for key routing. */
export type CandidateViewport = {
  page_starts: number[];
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

export type UserDictionaryLayer = "frequency" | "permanent";

type UserDictionaryEntry = {
  code: string;
  text: string;
  frequency: number | null;
};

export type UserDictionaryPage = {
  layer: UserDictionaryLayer;
  offset: number;
  total_count: number;
  entries: UserDictionaryEntry[];
};

export type UserDictionaryCounts = {
  frequency_count: number;
  permanent_count: number;
};

export type EngineRuntimeStatus = {
  engine_version: string;
  engine_commit: string;
  config_generation: number;
  dictionary_size: number;
  session_count: number;
  learning_available: boolean;
  learning_accepted: number;
  learning_persisted: number;
  learning_pending: number;
};

export type CandidateUiConfig = {
  candidates_per_page: number;
  theme: CandidateThemeId;
  enter_ms: number;
  exit_ms: number;
  highlight_ms: number;
};

export type OpenCcProfile = "unchanged" | "s2t" | "t2s";

export type ExtensionConfig = {
  emoji_enabled: boolean;
  opencc_profile: OpenCcProfile;
};

export type ToggleShortcutKeyId = "left_shift" | "right_shift" | "ctrl_space";
export type PagingShortcutId = "page_up_down" | "minus_equals";
export type AbbreviationPresetId = "first_letter" | "retroflex";

export type SettingsState = {
  candidate_ui: CandidateUiConfig;
  extensions: ExtensionConfig;
  learning_enabled: boolean;
  default_dictionary_enabled: boolean;
  max_correction_edits: number;
  first_letter_abbreviation: boolean;
  retroflex_abbreviation: boolean;
  data_dir: string;
  log_level: string;
  dictionaries: DictionaryItem[];
  octagram_models: OctagramModelItem[];
  user_dictionary_counts: UserDictionaryCounts | null;
  /** Read-only serialized effective engine key mappings. */
  key_mapping_json: string;
  /** Enabled input-mode toggle preset key ids from config.json. */
  toggle_input_shortcuts: ToggleShortcutKeyId[];
  /** Display labels of expert-edited toggle mappings from config.json. */
  custom_toggle_keys: string[];
  paging_shortcuts: PagingShortcutId[];
};

export type SettingsSection = "overview" | "appearance" | "dictionaries" | "octagram" | "user" | "system";
