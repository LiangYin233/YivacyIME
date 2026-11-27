export type ConfigIssue = { file: "runtime" | "engine" | "ui"; name: string; kind: string; location: string };

export type ScreenRect = { left: number; top: number; right: number; bottom: number };

export type CandidateItem = {
  id: number;
  text: string;
  annotation?: string | null;
};

/**
 * Current composition. `candidates` is the full ordered result set: the
 * window measures the rows and decides the page breaks and the highlight.
 */
export type CandidateSnapshot = {
  native_revision?: number;
  snapshot_revision?: number;
  /** Candidate batch the rows belong to, as published by the engine. */
  generation: number;
  selected_id: number | null;
  visible: boolean;
  selectable: boolean;
  anchor: ScreenRect;
  candidates: CandidateItem[];
  limits?: CandidateWindowLimits | null;
  hide_generation?: number | null;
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
  /** Candidate batch the page was measured against. */
  generation: number;
  /** Highlighted candidate as a zero-based offset inside the page. */
  selected_index?: number | null;
};

/** Candidates appended to the current snapshot by a later revision. */
export type CandidateAppendEvent = {
  candidates: CandidateItem[];
  native_revision: number;
};

/** Snapshot metadata updates that keep the measured candidate list. */
export type CandidateStateEvent = {
  state: CandidateStateUpdate;
  native_revision: number;
  limits?: CandidateWindowLimits | null;
  hide_generation?: number | null;
};

/** One flat `dictionary/*.dict.yaml` source merged into the shared image. */
export type DictionaryItem = {
  file: string;
  name: string;
  /** Rows recorded by the cached build; omitted until the cache matches. */
  rows: number | null;
  /** The cached image was built from a different source set. */
  stale: boolean;
};

export type OctagramModelItem = {
  id: string;
  name: string;
  bytes: number;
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
  dictionary_size: number;
  session_count: number;
  learning_available: boolean;
  learning_accepted: number;
  learning_persisted: number;
  learning_pending: number;
};

export type CandidateColors = {
  background: string;
  foreground: string;
  border: string;
  accent: string;
  selection: string;
  muted: string;
};

export type CandidateUiConfig = {
  candidates_per_page: number;
  colors: CandidateColors;
  enter_ms: number;
  exit_ms: number;
  highlight_ms: number;
};

export type OpenCcProfile =
  | "unchanged"
  | "s2t"
  | "s2tw"
  | "s2twp"
  | "s2hk"
  | "s2hkp"
  | "t2s"
  | "t2tw"
  | "t2twp"
  | "t2hk"
  | "t2hkp"
  | "tw2s"
  | "tw2sp"
  | "tw2t"
  | "tw2tp"
  | "hk2s"
  | "hk2sp"
  | "hk2t"
  | "hk2tp";

export type ExtensionConfig = {
  emoji_enabled: boolean;
  symbol_enabled: boolean;
  opencc_profile: OpenCcProfile;
};

export type ToggleShortcutKeyId = "left_shift" | "right_shift";
export type PagingShortcutId = "page_up_down" | "minus_equals";
export type AbbreviationPresetId = "first_letter" | "retroflex";
export type FuzzyPinyinConfig = {
  zh_z: boolean;
  ch_c: boolean;
  sh_s: boolean;
  an_ang: boolean;
  en_eng: boolean;
  in_ing: boolean;
  n_l: boolean;
  f_h: boolean;
};

export type KeyMapping = {
  key: {
    virtual_key: number;
    modifiers: number;
    scan_code?: number | null;
    extended?: boolean | null;
    unicode?: string | null;
    input_mode?: "chinese" | "english" | null;
    when_composing?: boolean | null;
  };
  trigger?: "down" | "tap";
  output:
    | { type: "insert_code" | "commit_text" | "commit_text_after_composition" | "enter_extension_or_commit_text"; text: string }
    | { type: "alternate_text_after_composition"; first: string; second: string }
    | { type: "move_cursor"; delta: number }
    | { type: "select_candidate_at"; ordinal: number }
    | { type: "navigate"; nav: CandidateNav }
    | { type: "backspace" | "delete" | "cancel" | "commit" | "select_candidate" | "toggle_input_mode" | "consume" | "pass_through" };
};

export type SettingsState = {
  candidate_ui: CandidateUiConfig;
  extensions: ExtensionConfig;
  learning_enabled: boolean;
  octagram_context_enabled: boolean;
  first_letter_abbreviation: boolean;
  retroflex_abbreviation: boolean;
  fuzzy_pinyin: FuzzyPinyinConfig;
  data_dir: string;
  log_level: string;
  dictionaries: DictionaryItem[];
  octagram_models: OctagramModelItem[];
  /** Effective engine key mappings. */
  key_mappings: KeyMapping[];
  /** Enabled input-mode toggle preset key ids from config.json. */
  toggle_input_shortcuts: ToggleShortcutKeyId[];
  /** Display labels of expert-edited toggle mappings from config.json. */
  custom_toggle_keys: string[];
  paging_shortcuts: PagingShortcutId[];
};

export type GuideExternalLink = "rime_ice" | "rime_wanxiang" | "rime_wanxiang_data";

export type SettingsSection = "overview" | "appearance" | "dictionaries" | "octagram" | "user" | "system" | "guide";
