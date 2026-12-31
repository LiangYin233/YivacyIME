import { DEFAULT_CANDIDATE_UI } from "../candidate/appearance";
import type { CommandArgs, CommandResult, SettingsChange, SettingsCommand } from "../commands";
import type {
  OctagramModelItem,
  PagingShortcutId,
  SettingsState,
  CandidateOverridePage,
  UserContextBigramRow,
  UserDictionaryLayer,
  UserDictionaryPage,
} from "../types";

const PREVIEW_OCTAGRAM_MODEL: OctagramModelItem = {
  id: "preview-octagram-daily",
  name: "日常表达搭配",
  bytes: 3_187_456,
  enabled: true,
};

const previewUserDictionaryEntries: Record<UserDictionaryLayer, UserDictionaryPage["entries"]> = {
  permanent: [
    { code: "nihao", text: "你好", frequency: 18 },
    { code: "beijing", text: "北京", frequency: 12 },
    { code: "jintian", text: "今天", frequency: 9 },
    { code: "xiexie", text: "谢谢", frequency: 7 },
    { code: "mingtian", text: "明天", frequency: 1, probation: true },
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

const previewBigrams: UserContextBigramRow[] = [
  { previous_word: "今天", next_word: "天气", frequency: 12 },
  { previous_word: "北京", next_word: "欢迎", frequency: 5 },
  { previous_word: "明天", next_word: "见", frequency: 9 },
];
const previewOverrides: CandidateOverridePage["entries"] = [
  { code: "nihao", text: "你好", kind: "pinned", weight: 1 },
];
const previewBackup = structuredClone({ ...previewUserDictionaryEntries, previewBigrams, previewOverrides });

function restorePreviewRows<T>(rows: T[], backup: T[]) {
  const unchanged = rows.length;
  rows.splice(0, rows.length, ...backup);
  return { added: Math.max(0, rows.length - unchanged), updated: 0, unchanged };
}

function compareKeys(left: string, right: string) {
  if (left === right) return 0;
  return left < right ? -1 : 1;
}

function previewPage<T>(rows: T[], { offset, page_size }: { offset: number; page_size: number }) {
  return { total_count: rows.length, entries: rows.slice(offset, offset + page_size) };
}

const previewDataDirectory = typeof __YIVACY_PREVIEW_DATA_DIR__ === "undefined"
  ? ""
  : __YIVACY_PREVIEW_DATA_DIR__;

const defaultSettings: SettingsState = {
  candidate_ui: DEFAULT_CANDIDATE_UI,
  extensions: { emoji_enabled: true, symbol_enabled: true, opencc_profile: "unchanged" },
  candidate_tags: { gram: false, user: true, onnx: false, correction: true },
  settings_theme: "system",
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
  dictionaries: [
    { file: "abbrev.dict.yaml", name: "abbrev", rows: 34124, stale: false },
    { file: "cuoyin.dict.yaml", name: "cuoyin", rows: 198, stale: false },
    { file: "diming.dict.yaml", name: "diming", rows: 89475, stale: false },
    { file: "duoyin.dict.yaml", name: "duoyin", rows: 4445, stale: false },
    { file: "en.dict.yaml", name: "wanxiang_english", rows: 72728, stale: false },
    { file: "jichu.dict.yaml", name: "jichu", rows: 1555343, stale: true },
  ],
  octagram_model: PREVIEW_OCTAGRAM_MODEL,
  toggle_input_shortcuts: ["shift"],
  paired_symbols: false,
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
      merged.dictionaries = storedSettings.dictionaries?.length
        ? merged.dictionaries.filter((item) => item.file.endsWith(".dict.yaml"))
        : defaults.dictionaries;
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

const PAGING_SHORTCUT_ORDER: readonly PagingShortcutId[] = ["page_up_down", "minus_equals", "brackets"];

let previewSettings: SettingsState | null = null;

function ensurePreviewSettings(): SettingsState {
  if (!previewSettings) previewSettings = loadPreviewSettings();
  return previewSettings;
}

function applyPreviewChange(current: SettingsState, change: SettingsChange): SettingsState {
  const draft = structuredClone(current);
  switch (change.type) {
    case "ui":
      if (change.candidate_ui !== undefined) draft.candidate_ui = change.candidate_ui;
      if (change.candidate_tags !== undefined) draft.candidate_tags = change.candidate_tags;
      if (change.settings_theme !== undefined) draft.settings_theme = change.settings_theme;
      break;
    case "runtime":
      if (change.extensions !== undefined) draft.extensions = change.extensions;
      if (change.log_level !== undefined) draft.log_level = change.log_level;
      if (change.toggle_shortcuts !== undefined) draft.toggle_input_shortcuts = change.toggle_shortcuts;
      if (change.paired_symbols !== undefined) draft.paired_symbols = change.paired_symbols;
      if (change.paging_shortcut !== undefined) {
        const { id, enabled } = change.paging_shortcut;
        draft.paging_shortcuts = PAGING_SHORTCUT_ORDER.filter((preset) =>
          preset === id ? enabled : draft.paging_shortcuts.includes(preset),
        );
      }
      break;
    case "engine":
      if (change.learning_enabled !== undefined) draft.learning_enabled = change.learning_enabled;
      if (change.octagram_context_enabled !== undefined) draft.octagram_context_enabled = change.octagram_context_enabled;
      if (change.reranker_enabled !== undefined) draft.reranker_enabled = change.reranker_enabled;
      if (change.reranker_context_enabled !== undefined) draft.reranker_context_enabled = change.reranker_context_enabled;
      if (change.abbreviation !== undefined) {
        if (change.abbreviation.id === "first_letter") draft.first_letter_abbreviation = change.abbreviation.enabled;
        else draft.retroflex_abbreviation = change.abbreviation.enabled;
      }
      if (change.fuzzy_pinyin !== undefined) draft.fuzzy_pinyin = change.fuzzy_pinyin;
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
    case "rebuild_dictionary":
      if (change.type === "remove_dictionary") {
        draft.dictionaries = draft.dictionaries.filter((item) => !change.files.includes(item.file));
      }
      for (const item of draft.dictionaries) item.stale = false;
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
    case "settings_get_engine_status":
      return null as CommandResult<K>;
    case "settings_user_data": {
      const { request } = args as CommandArgs<"settings_user_data">;
      switch (request.op) {
        case "list_entries": {
          const search = request.search.trim().toLowerCase();
          const rows = previewUserDictionaryEntries[request.layer].filter(({ text, code }) =>
            text.toLowerCase().includes(search) || code.toLowerCase().includes(search));
          if (request.sort !== "insertion") rows.sort((a, b) => compareKeys(a.code, b.code) || compareKeys(a.text, b.text));
          if (request.sort === "frequency") rows.sort((a, b) => (b.frequency ?? 0) - (a.frequency ?? 0));
          return { kind: "entries", data: previewPage(rows, request) } as CommandResult<K>;
        }
        case "list_bigrams": {
          const search = request.search.trim().toLowerCase();
          const rows = previewBigrams.filter(({ previous_word, next_word }) =>
            previous_word.toLowerCase().includes(search) || next_word.toLowerCase().includes(search));
          if (request.sort !== "insertion") {
            rows.sort((a, b) => compareKeys(a.previous_word, b.previous_word) || compareKeys(a.next_word, b.next_word));
          }
          if (request.sort === "frequency") rows.sort((a, b) => b.frequency - a.frequency);
          return { kind: "bigrams", data: previewPage(rows, request) } as CommandResult<K>;
        }
        case "delete_bigram": {
          const index = previewBigrams.findIndex((row) => row.previous_word === request.previous_word && row.next_word === request.next_word);
          if (index >= 0) previewBigrams.splice(index, 1);
          return { kind: "ack" } as CommandResult<K>;
        }
        case "delete_entry":
          previewUserDictionaryEntries[request.layer] = previewUserDictionaryEntries[request.layer].filter((row) => row.code !== request.code || row.text !== request.text);
          return { kind: "ack" } as CommandResult<K>;
        case "clear":
          if (request.scope === "permanent" || request.scope === "all") previewUserDictionaryEntries.permanent.length = 0;
          if (request.scope === "frequency" || request.scope === "all") previewUserDictionaryEntries.frequency.length = 0;
          if (request.scope === "context_bigram" || request.scope === "all") previewBigrams.length = 0;
          if (request.scope === "all") previewOverrides.length = 0;
          return { kind: "ack" } as CommandResult<K>;
        case "list_overrides":
          return { kind: "overrides", data: previewPage(previewOverrides, request) } as CommandResult<K>;
        case "clear_override": {
          const index = previewOverrides.findIndex((row) => row.code === request.code && row.text === request.text);
          if (index >= 0) previewOverrides.splice(index, 1);
          return { kind: "ack" } as CommandResult<K>;
        }
        case "clear_overrides":
          previewOverrides.length = 0;
          return { kind: "ack" } as CommandResult<K>;
        case "export_data":
          return { kind: "ack" } as CommandResult<K>;
        case "import_data":
          return {
            kind: "imported",
            data: {
              permanent: restorePreviewRows(previewUserDictionaryEntries.permanent, previewBackup.permanent),
              frequency: restorePreviewRows(previewUserDictionaryEntries.frequency, previewBackup.frequency),
              context_bigrams: restorePreviewRows(previewBigrams, previewBackup.previewBigrams),
              overrides: restorePreviewRows(previewOverrides, previewBackup.previewOverrides),
              reading_conflicts: 0,
            },
          } as CommandResult<K>;
      }
      break;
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
