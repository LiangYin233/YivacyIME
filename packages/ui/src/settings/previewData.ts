import { DEFAULT_CANDIDATE_UI } from "../candidate/appearance";
import type { CommandArgs, CommandResult, SettingsChange, SettingsCommand } from "../commands";
import type {
  OctagramModelItem,
  PagingShortcutId,
  SettingsState,
  UserDictionaryCounts,
  UserDictionaryLayer,
  UserDictionaryPage,
} from "../types";

const PREVIEW_OCTAGRAM_MODEL: OctagramModelItem = {
  id: "preview-octagram-daily",
  name: "日常表达搭配",
  bytes: 3_187_456,
  enabled: true,
};

const PREVIEW_USER_DICTIONARY_COUNTS: UserDictionaryCounts = {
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

function getPreviewUserDictionaryPage(
  layer: UserDictionaryLayer,
  offset: number,
  pageSize: number,
): UserDictionaryPage {
  const entries = previewUserDictionaryEntries[layer];
  return {
    total_count: entries.length,
    entries: entries.slice(offset, offset + pageSize),
  };
}

const previewDataDirectory = typeof __YIVACY_PREVIEW_DATA_DIR__ === "undefined"
  ? ""
  : __YIVACY_PREVIEW_DATA_DIR__;

const defaultSettings: SettingsState = {
  candidate_ui: DEFAULT_CANDIDATE_UI,
  extensions: { emoji_enabled: true, symbol_enabled: true, opencc_profile: "unchanged" },
  candidate_tags: { gram: false, user: true, onnx: false, correction: true },
  learning_enabled: true,
  octagram_context_enabled: false,
  reranker_enabled: true,
  reranker_context_enabled: true,
  first_letter_abbreviation: true,
  retroflex_abbreviation: true,
  fuzzy_pinyin: {
    zh_z: false,
    ch_c: false,
    sh_s: false,
    an_ang: false,
    en_eng: false,
    in_ing: false,
    n_l: false,
    f_h: false,
  },
  data_dir: previewDataDirectory,
  log_level: "warn",
  dictionaries: [],
  octagram_model: PREVIEW_OCTAGRAM_MODEL,
  toggle_input_shortcuts: ["left_shift", "right_shift"],
  paging_shortcuts: ["page_up_down", "minus_equals"],
};

function cloneDefault(): SettingsState {
  return structuredClone(defaultSettings);
}

function loadPreviewSettings(): SettingsState {
  const defaults = cloneDefault();
  try {
    const stored = localStorage.getItem("yivacy-settings");
    if (stored) {
      const storedSettings = JSON.parse(stored) as Partial<SettingsState>;
      const storedUi = storedSettings.candidate_ui;
      const merged: SettingsState = {
        ...defaults,
        ...storedSettings,
        candidate_ui: {
          ...defaults.candidate_ui,
          ...storedUi,
          colors: { ...defaults.candidate_ui.colors, ...storedUi?.colors },
          dark_colors: { ...defaults.candidate_ui.dark_colors, ...storedUi?.dark_colors },
        },
        extensions: { ...defaults.extensions, ...storedSettings.extensions },
        candidate_tags: { ...defaults.candidate_tags, ...storedSettings.candidate_tags },
        fuzzy_pinyin: { ...defaults.fuzzy_pinyin, ...storedSettings.fuzzy_pinyin },
      };
      merged.data_dir = previewDataDirectory;
      merged.dictionaries = merged.dictionaries.filter((item) => item.file.endsWith(".dict.yaml"));
      if (merged.octagram_model === undefined) {
        merged.octagram_model = structuredClone(PREVIEW_OCTAGRAM_MODEL);
      }
      return merged;
    }
  } catch {
    // Local preview can run with storage disabled.
  }
  return defaults;
}

function persistPreviewSettings(settings: SettingsState) {
  try {
    localStorage.setItem("yivacy-settings", JSON.stringify(settings));
  } catch {
    /* optional preview persistence */
  }
}

const PAGING_SHORTCUT_ORDER: readonly PagingShortcutId[] = ["page_up_down", "minus_equals"];

let previewSettings: SettingsState | null = null;

function ensurePreviewSettings(): SettingsState {
  if (!previewSettings) previewSettings = loadPreviewSettings();
  return previewSettings;
}

function applyPreviewChange(current: SettingsState, change: SettingsChange): SettingsState {
  const draft = structuredClone(current);
  switch (change.type) {
    case "candidate_ui":
      draft.candidate_ui = change.config;
      break;
    case "learning":
      draft.learning_enabled = change.enabled;
      break;
    case "extensions":
      draft.extensions = change.extensions;
      break;
    case "candidate_tags":
      draft.candidate_tags = change.candidate_tags;
      break;
    case "log_level":
      draft.log_level = change.level;
      break;
    case "toggle_shortcuts":
      draft.toggle_input_shortcuts = change.keys;
      break;
    case "paging_shortcut":
      draft.paging_shortcuts = PAGING_SHORTCUT_ORDER.filter((id) =>
        id === change.id ? change.enabled : draft.paging_shortcuts.includes(id),
      );
      break;
    case "abbreviation":
      if (change.id === "first_letter") draft.first_letter_abbreviation = change.enabled;
      else draft.retroflex_abbreviation = change.enabled;
      break;
    case "fuzzy_pinyin":
      draft.fuzzy_pinyin = change.fuzzy_pinyin;
      break;
    case "import_dictionary": {
      for (const path of change.paths) {
        const fileName = path.split(/[\\/]/).pop() || path;
        const name = fileName.replace(/\.dict\.yaml$/i, "");
        draft.dictionaries = [
          ...draft.dictionaries.filter((item) => item.file !== fileName),
          { file: fileName, name, rows: null, stale: true },
        ].sort((left, right) => left.file.localeCompare(right.file));
      }
      break;
    }
    case "remove_dictionary":
      draft.dictionaries = draft.dictionaries.filter((item) => item.file !== change.file);
      break;
    case "rebuild_dictionary":
      draft.dictionaries = draft.dictionaries.map((item) => ({ ...item, stale: false }));
      break;
    case "import_octagram_model": {
      const fileName = change.path.split(/[\\/]/).pop() || change.path;
      draft.octagram_model = {
        id: `octagram-preview-${Date.now()}`,
        name: fileName.replace(/\.[^.]+$/, ""),
        bytes: 0,
        enabled: true,
      };
      break;
    }
    case "remove_octagram_model":
      draft.octagram_model = null;
      break;
    case "octagram_model_enabled":
      if (draft.octagram_model) {
        draft.octagram_model = { ...draft.octagram_model, enabled: change.enabled };
      }
      break;
    case "octagram_context":
      draft.octagram_context_enabled = change.enabled;
      break;
    case "reranker":
      draft.reranker_enabled = change.enabled;
      break;
    case "reranker_context":
      draft.reranker_context_enabled = change.enabled;
      break;
    default:
      change satisfies never;
  }
  return draft;
}

export function invokePreviewSettings<K extends SettingsCommand>(
  command: K,
  args: CommandArgs<K>,
): CommandResult<K> | undefined {
  switch (command) {
    case "settings_get_state":
      return structuredClone(ensurePreviewSettings()) as CommandResult<K>;
    case "candidate_get_ui_config":
      return structuredClone(ensurePreviewSettings().candidate_ui) as CommandResult<K>;
    case "settings_get_candidate_override_page":
      return { total_count: 0, entries: [] } as CommandResult<K>;
    case "candidate_get_tags":
      return structuredClone(ensurePreviewSettings().candidate_tags) as CommandResult<K>;
    case "settings_get_engine_status":
      return null as CommandResult<K>;
    case "settings_get_user_dictionary_counts":
      return { ...PREVIEW_USER_DICTIONARY_COUNTS } as CommandResult<K>;
    case "settings_get_user_dictionary_page": {
      const pageArgs = args as CommandArgs<"settings_get_user_dictionary_page">;
      return getPreviewUserDictionaryPage(pageArgs.layer, pageArgs.offset, pageArgs.pageSize) as CommandResult<K>;
    }
    case "settings_take_pending_section":
      return null as CommandResult<K>;
    case "settings_open_guide_link": {
      const linkArgs = args as CommandArgs<"settings_open_guide_link">;
      const urls = {
        rime_ice: "https://github.com/iDvel/rime-ice",
        rime_wanxiang: "https://github.com/amzxyz/rime-wanxiang",
        rime_wanxiang_data: "https://github.com/amzxyz/rime-wanxiang-data",
      };
      window.open(urls[linkArgs.link], "_blank", "noopener,noreferrer");
      return null as CommandResult<K>;
    }
    case "settings_update": {
      const updateArgs = args as CommandArgs<"settings_update">;
      previewSettings = applyPreviewChange(ensurePreviewSettings(), updateArgs.change);
      persistPreviewSettings(previewSettings);
      return structuredClone(previewSettings) as CommandResult<K>;
    }
    default:
      return undefined;
  }
}
