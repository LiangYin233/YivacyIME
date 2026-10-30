import { DEFAULT_CANDIDATE_UI } from "../candidate/appearance";
import type { SettingsState } from "../types";
import type {
  OctagramModelItem,
  UserDictionaryCounts,
  UserDictionaryLayer,
  UserDictionaryPage,
} from "../types";

export const PREVIEW_OCTAGRAM_MODELS: OctagramModelItem[] = [
  {
    id: "preview-octagram-daily",
    name: "日常表达搭配",
    bytes: 3_187_456,
    sha256: "6e3a4b1d9f2c7a8051e6d3b4c9f2a7e06e3a4b1d9f2c7a8051e6d3b4c9f2a7e0",
    enabled: true,
  },
  {
    id: "preview-octagram-news",
    name: "新闻语料搭配",
    bytes: 8_460_288,
    sha256: "a24d7c0e5b1f9386d0a4c2e7f5b1d9a0a24d7c0e5b1f9386d0a4c2e7f5b1d9a0",
    enabled: false,
  },
];

export const PREVIEW_USER_DICTIONARY_COUNTS: UserDictionaryCounts = {
  permanent_count: 5,
  frequency_count: 6,
};

const previewUserDictionaryEntries: Record<UserDictionaryLayer, UserDictionaryPage["entries"]> = {
  permanent: [
    { code: "nihao", text: "你好", frequency: 18 },
    { code: "beijing", text: "北京", frequency: 12 },
    { code: "jintian", text: "今天", frequency: 9 },
    { code: "xiexie", text: "谢谢", frequency: 7 },
    { code: "mingtian", text: "明天", frequency: 5 },
  ],
  frequency: [
    { code: "zhongguo", text: "中国", frequency: 36 },
    { code: "tianqi", text: "天气", frequency: 28 },
    { code: "keyi", text: "可以", frequency: 21 },
    { code: "yijing", text: "已经", frequency: 16 },
    { code: "meiguanxi", text: "没关系", frequency: 11 },
    { code: "zaijian", text: "再见", frequency: 8 },
  ],
};

export function getPreviewUserDictionaryPage(
  layer: UserDictionaryLayer,
  offset: number,
  pageSize: number,
): UserDictionaryPage {
  const entries = previewUserDictionaryEntries[layer];
  return {
    layer,
    offset,
    total_count: entries.length,
    entries: entries.slice(offset, offset + pageSize),
  };
}

export const PREVIEW_KEY_MAPPING_JSON = JSON.stringify([
  {
    key: { virtual_key: 32, modifiers: 2 },
    trigger: "tap",
    output: { type: "toggle_input_mode" },
  },
  {
    key: { virtual_key: 32, modifiers: 0, input_mode: "chinese" },
    output: { type: "commit" },
  },
  {
    key: { virtual_key: 13, modifiers: 0, input_mode: "chinese" },
    output: { type: "commit" },
  },
  {
    key: { virtual_key: 38, modifiers: 0, input_mode: "chinese" },
    output: { type: "navigate", nav: { move: { delta: -1 } } },
  },
  {
    key: { virtual_key: 40, modifiers: 0, input_mode: "chinese" },
    output: { type: "navigate", nav: { move: { delta: 1 } } },
  },
  {
    key: { virtual_key: 188, modifiers: 0, input_mode: "chinese" },
    output: { type: "commit_text_after_composition", text: "，" },
  },
  {
    key: { virtual_key: 222, unicode: "'", modifiers: 0, input_mode: "chinese", when_composing: true },
    output: { type: "insert_code", text: "'" },
  },
  {
    key: { virtual_key: 222, modifiers: 0, input_mode: "chinese", when_composing: false },
    output: { type: "alternate_text_after_composition", first: "‘", second: "’" },
  },
  {
    key: { virtual_key: 222, modifiers: 1, input_mode: "chinese" },
    output: { type: "alternate_text_after_composition", first: "“", second: "”" },
  },
]);

const previewDataDirectory = typeof __YIVACY_PREVIEW_DATA_DIR__ === "undefined"
  ? ""
  : __YIVACY_PREVIEW_DATA_DIR__;

const defaultSettings: SettingsState = {
  candidate_ui: DEFAULT_CANDIDATE_UI,
  extensions: { emoji_enabled: true, opencc_profile: "unchanged" },
  learning_enabled: true,
  max_correction_edits: 1,
  first_letter_abbreviation: true,
  retroflex_abbreviation: true,
  data_dir: previewDataDirectory,
  log_level: "warn",
  dictionaries: [{
    id: "import-yivacyime",
    name: "Yivacy 默认词典",
    entries: 0,
    hash: "随应用安装",
    license: "随应用安装",
    enabled: true,
    source: "随应用安装",
  }],
  octagram_models: PREVIEW_OCTAGRAM_MODELS,
  user_dictionary_counts: PREVIEW_USER_DICTIONARY_COUNTS,
  key_mapping_json: PREVIEW_KEY_MAPPING_JSON,
  toggle_input_shortcuts: ["left_shift", "right_shift"],
  custom_toggle_keys: [],
  paging_shortcuts: ["page_up_down"],
};

function cloneDefault(): SettingsState {
  return structuredClone(defaultSettings);
}

export function loadPreviewSettings(): SettingsState {
  try {
    const stored = localStorage.getItem("yivacy-settings");
    if (stored) {
      const storedSettings = JSON.parse(stored) as Record<string, unknown>;
      const merged = { ...cloneDefault(), ...storedSettings } as SettingsState;
      merged.data_dir = previewDataDirectory;
      merged.dictionaries = merged.dictionaries.filter((item) => item.id.startsWith("import-"));
      if (merged.octagram_models.length === 0) {
        merged.octagram_models = structuredClone(PREVIEW_OCTAGRAM_MODELS);
      }
      merged.user_dictionary_counts = { ...PREVIEW_USER_DICTIONARY_COUNTS };
      if (!merged.key_mapping_json || merged.key_mapping_json === "[]") {
        merged.key_mapping_json = PREVIEW_KEY_MAPPING_JSON;
      }
      return merged;
    }
  } catch {
    // Local preview can run with storage disabled.
  }
  return cloneDefault();
}

export function persistPreviewSettings(settings: SettingsState) {
  try {
    localStorage.setItem("yivacy-settings", JSON.stringify({ ...settings, user_dictionary_counts: null }));
  } catch {
    /* optional preview persistence */
  }
}
