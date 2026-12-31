import { useState } from "react";
import ExpandMoreOutlinedIcon from "@mui/icons-material/ExpandMoreOutlined";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";
import { SettingsSelect } from "../components/SettingsSelect";
import { usePendingAction } from "../usePendingAction";
import type { FuzzyPinyinConfig, OpenCcProfile, PagingShortcutId, ToggleShortcutKeyId } from "../../types";

const OPENCC_OPTIONS: { value: OpenCcProfile; label: string }[] = [
  { value: "s2t", label: "简体 → 繁体" },
  { value: "s2tw", label: "简体 → 台湾正体" },
  { value: "s2twp", label: "简体 → 台湾正体（含惯用词）" },
  { value: "s2hk", label: "简体 → 香港繁体" },
];

const TOGGLE_SHORTCUTS: { id: ToggleShortcutKeyId; label: string }[] = [
  { id: "shift", label: "Shift" },
  { id: "ctrl", label: "Ctrl" },
];

const PAGING_SHORTCUTS: { id: PagingShortcutId; label: string }[] = [
  { id: "page_up_down", label: "Page Up / Page Down" },
  { id: "minus_equals", label: "- / =" },
  { id: "brackets", label: "[ / ]" },
];

const FUZZY_PINYIN_OPTIONS: { id: keyof FuzzyPinyinConfig; label: string }[] = [
  { id: "zh_z", label: "zh / z" },
  { id: "ch_c", label: "ch / c" },
  { id: "sh_s", label: "sh / s" },
  { id: "an_ang", label: "an / ang" },
  { id: "en_eng", label: "en / eng" },
  { id: "in_ing", label: "in / ing" },
  { id: "n_l", label: "n / l" },
  { id: "f_h", label: "f / h" },
];

function withToggled<T extends string>(all: readonly { id: T }[], current: readonly T[], id: T, enabled: boolean): T[] {
  return all
    .filter((shortcut) => shortcut.id === id ? enabled : current.includes(shortcut.id))
    .map((shortcut) => shortcut.id);
}

function ToggleLine({ id, label, hint, checked, disabled, onChange }: {
  id: string;
  label: string;
  hint?: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (enabled: boolean) => void;
}) {
  return (
    <div className="setting-line">
      <span><strong>{label}</strong>{hint ? <small>{hint}</small> : null}</span>
      <Toggle id={id} ariaLabel={label} checked={checked} disabled={disabled} onChange={onChange} />
    </div>
  );
}

function ShortcutToggleGroup<T extends string>({ catalog, idPrefix, ariaSuffix, value, disabled, onChange }: {
  catalog: readonly { id: T; label: string }[];
  idPrefix: string;
  ariaSuffix: string;
  value: readonly T[];
  disabled: boolean;
  onChange: (id: T, enabled: boolean) => void;
}) {
  return (
    <div className="shortcut-toggle-group">
      {catalog.map((shortcut) => {
        const id = `${idPrefix}-${shortcut.id}`;
        return (
          <span className="shortcut-toggle" key={shortcut.id}>
            <Toggle
              id={id}
              ariaLabel={`${shortcut.label}${ariaSuffix}`}
              checked={value.includes(shortcut.id)}
              disabled={disabled}
              onChange={(enabled) => onChange(shortcut.id, enabled)}
            />
            <label htmlFor={id}>{shortcut.label}</label>
          </span>
        );
      })}
    </div>
  );
}

export function OverviewPage() {
  const { settings, update } = useSettings();
  const [savingInputPreference, runPending] = usePendingAction();
  const [fuzzyPinyinExpanded, setFuzzyPinyinExpanded] = useState(false);
  const selectedFuzzyPinyin = FUZZY_PINYIN_OPTIONS.filter((option) => settings.fuzzy_pinyin[option.id]).map((option) => option.id);

  const saveInputPreference = (...args: Parameters<typeof update>) =>
    runPending(() => update(...args));

  const saveExtensions = (
    patch: Partial<typeof settings.extensions>,
    message: string,
  ) => saveInputPreference({ type: "runtime", extensions: { ...settings.extensions, ...patch } }, message);

  return (
    <div className="page-stack overview-primary">
      <section className="panel settings-card">
        <div className="panel-heading"><div><h2>快捷键</h2></div></div>
        <div className="setting-list">
          <div className="setting-line shortcut-setting">
            <span><strong>切换中英文模式</strong><small>可使用语言栏按钮切换。</small></span>
            <ShortcutToggleGroup
              catalog={TOGGLE_SHORTCUTS}
              idPrefix="toggle-shortcut"
              ariaSuffix="切换中英文"
              value={settings.toggle_input_shortcuts}
              disabled={savingInputPreference}
              onChange={(id, enabled) => {
                const keys = withToggled(TOGGLE_SHORTCUTS, settings.toggle_input_shortcuts, id, enabled);
                void saveInputPreference({ type: "runtime", toggle_shortcuts: keys }, "切换快捷键已保存");
              }}
            />
          </div>
          <div className="setting-line shortcut-setting">
            <span><strong>候选翻页</strong><small>显示候选时使用</small></span>
            <ShortcutToggleGroup
              catalog={PAGING_SHORTCUTS}
              idPrefix="paging-shortcut"
              ariaSuffix="翻页"
              value={settings.paging_shortcuts}
              disabled={savingInputPreference}
              onChange={(id, enabled) => void saveInputPreference({ type: "runtime", paging_shortcut: { id, enabled } }, "翻页快捷键已保存")}
            />
          </div>
          <ToggleLine
            id="paired-symbols"
            label="符号成对输入"
            hint="中文输入时自动补齐括号、引号和书名号，光标停在中间"
            checked={settings.paired_symbols}
            disabled={savingInputPreference}
            onChange={(enabled) => void saveInputPreference({ type: "runtime", paired_symbols: enabled }, "符号成对输入设置已保存")}
          />
        </div>
      </section>

      <section className="panel settings-card">
        <div className="panel-heading"><div><h2>拼音输入</h2></div></div>
        <div className="setting-list">
          <ToggleLine
            id="first-letter-abbreviation"
            label="首字母简拼"
            hint="例如 nh → 你好"
            checked={settings.first_letter_abbreviation}
            disabled={savingInputPreference}
            onChange={(enabled) => void saveInputPreference({ type: "engine", abbreviation: { id: "first_letter", enabled } }, "简拼设置已保存")}
          />
          <ToggleLine
            id="retroflex-abbreviation"
            label="zh / ch / sh 简拼"
            hint="使用双字母声母简拼；末尾拼音补全始终保留"
            checked={settings.retroflex_abbreviation}
            disabled={savingInputPreference}
            onChange={(enabled) => void saveInputPreference({ type: "engine", abbreviation: { id: "retroflex", enabled } }, "简拼设置已保存")}
          />
          <div className="setting-disclosure">
            <button
              className="setting-disclosure-trigger"
              type="button"
              aria-expanded={fuzzyPinyinExpanded}
              aria-controls="fuzzy-pinyin-options"
              onClick={() => setFuzzyPinyinExpanded((expanded) => !expanded)}
            >
              <span className="setting-disclosure-copy">
                <strong>模糊音</strong>
                <small>放宽部分声母和韵母的匹配规则</small>
              </span>
              <span className="setting-disclosure-count">已选 {selectedFuzzyPinyin.length} 项</span>
              <ExpandMoreOutlinedIcon className="setting-disclosure-icon" aria-hidden="true" fontSize="inherit" />
            </button>
            <div id="fuzzy-pinyin-options" className="setting-disclosure-panel" hidden={!fuzzyPinyinExpanded}>
              <ShortcutToggleGroup
                catalog={FUZZY_PINYIN_OPTIONS}
                idPrefix="fuzzy-pinyin"
                ariaSuffix="模糊音"
                value={selectedFuzzyPinyin}
                disabled={savingInputPreference}
                onChange={(id, enabled) => {
                  const fuzzy_pinyin = { ...settings.fuzzy_pinyin, [id]: enabled };
                  void saveInputPreference({ type: "engine", fuzzy_pinyin }, "模糊音设置已保存");
                }}
              />
            </div>
          </div>
        </div>
      </section>

      <section className="panel settings-card">
        <div className="panel-heading"><div><h2>个性化与联想</h2></div></div>
        <div className="setting-list">
          <ToggleLine
            id="learning-toggle"
            label="个性化学习"
            checked={settings.learning_enabled}
            disabled={savingInputPreference}
            onChange={(enabled) => void saveInputPreference({ type: "engine", learning_enabled: enabled }, enabled ? "个性化学习已开启" : "个性化学习已关闭")}
          />
          <ToggleLine
            id="emoji-enabled"
            label="表情联想"
            hint="完整词条匹配时显示 Emoji 候选"
            checked={settings.extensions.emoji_enabled}
            disabled={savingInputPreference}
            onChange={(emoji_enabled) => void saveExtensions({ emoji_enabled }, "表情联想设置已保存")}
          />
          <ToggleLine
            id="symbol-enabled"
            label="符号联想"
            hint="完整词条匹配时显示符号候选"
            checked={settings.extensions.symbol_enabled}
            disabled={savingInputPreference}
            onChange={(symbol_enabled) => void saveExtensions({ symbol_enabled }, "符号联想设置已保存")}
          />
        </div>
      </section>

      <section className="panel settings-card">
        <div className="panel-heading"><div><h2>输出设置</h2></div></div>
        <div className="setting-list">
          <label className="setting-line" htmlFor="opencc-profile">
            <span><strong>输出字形</strong></span>
            <SettingsSelect
              id="opencc-profile"
              width="wide"
              value={settings.extensions.opencc_profile}
              disabled={savingInputPreference}
              onChange={(event) => void saveExtensions(
                { opencc_profile: event.currentTarget.value as typeof settings.extensions.opencc_profile },
                "输出字形设置已保存",
              )}
            >
              <option value="unchanged">保持原文</option>
              {OPENCC_OPTIONS.map((option) => (
                <option key={option.value} value={option.value}>{option.label}</option>
              ))}
            </SettingsSelect>
          </label>
        </div>
      </section>
    </div>
  );
}
