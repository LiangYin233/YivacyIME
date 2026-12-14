export type ConfigIssue = { file: "runtime" | "engine" | "ui"; name: string; kind: string; location: string };

export type ScreenRect = { left: number; top: number; right: number; bottom: number };

export type CandidateTag = "correction" | "gram" | "onnx" | "user";

export type CandidateItem = {
  id: number;
  text: string;
  tags?: CandidateTag[];
  annotation?: string | null;
  /** False when the engine cannot apply user actions to this row. */
  actionable: boolean;
  /** True while the engine keeps this row pinned to the front of every list. */
  pinned?: boolean;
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
type CandidateNav = { move: { delta: number } } | { page: { delta: number } };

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

export type UserDictionarySort = "frequency" | "insertion" | "alphabetical";

export type UserDictionaryEntry = {
  probation?: boolean;
  code: string;
  text: string;
  frequency: number | null;
};

export type UserDictionaryPage = {
  total_count: number;
  entries: UserDictionaryEntry[];
};

export type UserDictionaryCounts = {
  frequency_count: number;
  permanent_count: number;
  bigram_count: number;
};

export type UserContextBigramRow = {
  previous_word: string;
  next_word: string;
  frequency: number;
};

export type UserContextBigramPage = {
  total_count: number;
  entries: UserContextBigramRow[];
};

export type MergeCounts = { added: number; updated: number; unchanged: number };

export type UserDataMergeReport = {
  permanent: MergeCounts;
  frequency: MergeCounts;
  context_bigrams: MergeCounts;
  overrides: MergeCounts;
  reading_conflicts: number;
};

export type CandidateActionKind =
  | "block"
  | "pin"
  | "delete_user_entry"
  | { adjust_count: { delta: number } };

export type CandidateOverrideKind = "blocked" | "pinned";

type CandidateOverrideRow = {
  code: string;
  text: string;
  kind: CandidateOverrideKind;
  weight: number;
};

export type CandidateOverridePage = {
  total_count: number;
  entries: CandidateOverrideRow[];
};

/** The candidate the open menu acts on. */
export type CandidateMenuTarget = {
  candidate_id: number;
  text: string;
  snapshot_revision: number;
  actionable: boolean;
  /** True when the candidate is a user dictionary word. */
  user_entry: boolean;
  /** True while the candidate is pinned to the front of every list. */
  pinned: boolean;
  /** Center of the candidate card, in the candidate window's CSS pixels. */
  anchor_x: number;
  anchor_y: number;
  /** Longest side the menu may use, in menu page pixels; the native side fills both. */
  max_width?: number;
  max_height?: number;
  /** Identifies this opening, echoed back with the measured menu size. */
  menu_id?: number;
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

export type CandidateLayout = "horizontal" | "vertical";

export type CandidateUiConfig = {
  layout: CandidateLayout;
  candidates_per_page: number;
  colors: CandidateColors;
  dark_colors: CandidateColors;
  enter_ms: number;
  exit_ms: number;
  highlight_ms: number;
  /** Whether resting the pointer on a candidate opens its action menu. */
  candidate_menu_enabled: boolean;
};

export type OpenCcProfile =
  | "unchanged"
  | "s2t"
  | "s2tw"
  | "s2twp"
  | "s2hk"
  | "s2hkp";

export type ExtensionConfig = {
  emoji_enabled: boolean;
  symbol_enabled: boolean;
  opencc_profile: OpenCcProfile;
};

export type CandidateTagConfig = {
  gram: boolean;
  user: boolean;
  onnx: boolean;
  correction: boolean;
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

export type SettingsState = {
  candidate_ui: CandidateUiConfig;
  extensions: ExtensionConfig;
  candidate_tags: CandidateTagConfig;
  learning_enabled: boolean;
  octagram_context_enabled: boolean;
  reranker_enabled: boolean;
  reranker_context_enabled: boolean;
  first_letter_abbreviation: boolean;
  retroflex_abbreviation: boolean;
  fuzzy_pinyin: FuzzyPinyinConfig;
  data_dir: string;
  log_level: string;
  dictionaries: DictionaryItem[];
  octagram_model: OctagramModelItem | null;
  /** Enabled input-mode toggle preset key ids from config.json. */
  toggle_input_shortcuts: ToggleShortcutKeyId[];
  paging_shortcuts: PagingShortcutId[];
};

export type GuideExternalLink = "rime_ice" | "rime_wanxiang" | "rime_wanxiang_data";

export type SettingsSection = "overview" | "appearance" | "dictionaries" | "octagram" | "user" | "system" | "guide";
