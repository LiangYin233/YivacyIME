import { useState } from "react";
import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import RefreshOutlinedIcon from "@mui/icons-material/RefreshOutlined";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";
import type { AbbreviationPresetId, PagingShortcutId, ToggleShortcutKeyId } from "../../types";

const TOGGLE_SHORTCUTS: { id: ToggleShortcutKeyId; label: string }[] = [
  { id: "left_shift", label: "左 Shift" },
  { id: "right_shift", label: "右 Shift" },
  { id: "ctrl_space", label: "Ctrl + 空格" },
];

const PAGING_SHORTCUTS: { id: PagingShortcutId; label: string }[] = [
  { id: "page_up_down", label: "Page Up / Page Down" },
  { id: "minus_equals", label: "- / =" },
];

export function OverviewPage() {
  const { settings, update, refresh, refreshEngineStatus, setActiveSection } = useSettings();
  const dictionaryCounts = settings.user_dictionary_counts;
  const [savingInputPreference, setSavingInputPreference] = useState(false);

  const saveInputPreference = async (...args: Parameters<typeof update>) => {
    setSavingInputPreference(true);
    try {
      await update(...args);
    } finally {
      setSavingInputPreference(false);
    }
  };

  const saveExtensions = (
    extensions: typeof settings.extensions,
    message: string,
  ) => saveInputPreference("settings_set_extensions", { extensions }, (draft) => {
    draft.extensions = extensions;
  }, message);

  const setPagingShortcut = async (id: PagingShortcutId, enabled: boolean) => {
    await saveInputPreference("settings_set_paging_shortcut", { id, enabled }, (draft) => {
      draft.paging_shortcuts = PAGING_SHORTCUTS
        .filter((shortcut) => shortcut.id === id ? enabled : draft.paging_shortcuts.includes(shortcut.id))
        .map((shortcut) => shortcut.id);
    }, "翻页快捷键已保存，重启引擎后生效");
  };

  const setAbbreviation = async (id: AbbreviationPresetId, enabled: boolean) => {
    await saveInputPreference("settings_set_abbreviation", { id, enabled }, (draft) => {
      if (id === "first_letter") draft.first_letter_abbreviation = enabled;
      else draft.retroflex_abbreviation = enabled;
    }, "简拼设置已保存，重启引擎后生效");
  };

  const setToggleShortcut = async (id: ToggleShortcutKeyId, enabled: boolean) => {
    const keys = TOGGLE_SHORTCUTS
      .filter((shortcut) => (shortcut.id === id ? enabled : settings.toggle_input_shortcuts.includes(shortcut.id)))
      .map((shortcut) => shortcut.id);
    await saveInputPreference("settings_set_toggle_shortcuts", { keys }, (draft) => {
      draft.toggle_input_shortcuts = keys;
    }, "切换快捷键已保存，重启引擎后生效");
  };

  return (
    <div className="overview-layout">
      <div className="page-stack overview-primary">
        <section className="panel settings-card">
          <div className="panel-heading">
            <div><h2>快捷键</h2></div>
          </div>
          <div className="setting-list">
            <div className="setting-line shortcut-setting">
              <span><strong>切换中英文模式</strong><small>点按所选按键切换，也可点击 Windows 语言栏图标</small></span>
              <div className="shortcut-toggle-group">
                {TOGGLE_SHORTCUTS.map((shortcut) => (
                  <span className="shortcut-toggle" key={shortcut.id}>
                    <Toggle
                      id={`toggle-shortcut-${shortcut.id}`}
                      ariaLabel={`${shortcut.label}切换中英文`}
                      checked={settings.toggle_input_shortcuts.includes(shortcut.id)}
                      disabled={savingInputPreference}
                      onChange={(enabled) => void setToggleShortcut(shortcut.id, enabled)}
                    />
                    <label htmlFor={`toggle-shortcut-${shortcut.id}`}>{shortcut.label}</label>
                  </span>
                ))}
              </div>
            </div>
            {settings.custom_toggle_keys.length > 0 ? (
              <div className="setting-line">
                <span><strong>自定义切换键</strong><small>来自配置文件，修改需编辑 config.json</small></span>
                <div className="shortcut-custom-keys">{settings.custom_toggle_keys.join("、")}</div>
              </div>
            ) : null}
            <div className="setting-line shortcut-setting">
              <span><strong>候选翻页</strong><small>中文输入时使用，重启引擎后生效</small></span>
              <div className="shortcut-toggle-group">
                {PAGING_SHORTCUTS.map((shortcut) => <span className="shortcut-toggle" key={shortcut.id}>
                  <Toggle id={`paging-shortcut-${shortcut.id}`} ariaLabel={`${shortcut.label}翻页`}
                    checked={settings.paging_shortcuts.includes(shortcut.id)} disabled={savingInputPreference}
                    onChange={(enabled) => void setPagingShortcut(shortcut.id, enabled)} />
                  <label htmlFor={`paging-shortcut-${shortcut.id}`}>{shortcut.label}</label>
                </span>)}
              </div>
            </div>
          </div>
        </section>
        <section className="panel settings-card">
          <div className="panel-heading"><div><h2>输入行为</h2></div></div>
          <div className="setting-list">
            <div className="setting-line">
              <span><strong>个性化学习</strong></span>
              <Toggle id="learning-toggle" ariaLabel="个性化学习" checked={settings.learning_enabled} onChange={(enabled) => void update("settings_set_learning", { enabled }, (draft) => { draft.learning_enabled = enabled; }, enabled ? "个性化学习已开启，重启引擎后生效" : "个性化学习已关闭，重启引擎后生效")} />
            </div>
            <label className="setting-line correction-setting" htmlFor="max-correction-edits">
              <span><strong>拼音错拼纠正</strong><small>允许的纠错次数，包括邻键、错拼和漏字；重启引擎后生效</small></span>
              <div className="correction-control">
                <div className="correction-slider-row">
                  <input
                    id="max-correction-edits"
                    className="correction-slider"
                    type="range"
                    min={0}
                    max={2}
                    step={1}
                    value={settings.max_correction_edits}
                    aria-label="拼音错拼纠正次数"
                    aria-valuetext={settings.max_correction_edits === 0 ? "关闭" : `最多纠正 ${settings.max_correction_edits} 处`}
                    onChange={(event) => {
                      const maxCorrectionEdits = event.currentTarget.valueAsNumber;
                      void update("settings_set_max_correction_edits", { maxCorrectionEdits }, (draft) => {
                        draft.max_correction_edits = maxCorrectionEdits;
                      }, "拼音错拼纠正设置已保存，重启引擎后生效");
                    }}
                  />
                </div>
                <div className="correction-scale" aria-hidden="true"><span>关闭</span><span>1 处</span><span>2 处</span></div>
              </div>
            </label>
            <div className="setting-line">
              <span><strong>首字母简拼</strong><small>例如 nh → 你好；重启引擎后生效</small></span>
              <Toggle id="first-letter-abbreviation" ariaLabel="首字母简拼" checked={settings.first_letter_abbreviation}
                disabled={savingInputPreference} onChange={(enabled) => void setAbbreviation("first_letter", enabled)} />
            </div>
            <div className="setting-line">
              <span><strong>zh / ch / sh 简拼</strong><small>使用双字母声母简拼；末尾拼音补全始终保留</small></span>
              <Toggle id="retroflex-abbreviation" ariaLabel="zh / ch / sh 简拼" checked={settings.retroflex_abbreviation}
                disabled={savingInputPreference} onChange={(enabled) => void setAbbreviation("retroflex", enabled)} />
            </div>
            <div className="setting-line">
              <span><strong>表情联想</strong><small>完整词条匹配时显示 Emoji 候选；重启引擎后生效</small></span>
              <Toggle
                id="emoji-enabled"
                ariaLabel="表情联想"
                checked={settings.extensions.emoji_enabled}
                disabled={savingInputPreference}
                onChange={(enabled) => {
                  const extensions = { ...settings.extensions, emoji_enabled: enabled };
                  void saveExtensions(extensions, "表情联想设置已保存，重启引擎后生效");
                }}
              />
            </div>
            <label className="setting-line log-level-setting" htmlFor="opencc-profile">
              <span><strong>输出字形</strong><small>候选显示与上屏使用所选字形；重启引擎后生效</small></span>
              <select
                id="opencc-profile"
                value={settings.extensions.opencc_profile}
                disabled={savingInputPreference}
                onChange={(event) => {
                  const extensions = {
                    ...settings.extensions,
                    opencc_profile: event.currentTarget.value as typeof settings.extensions.opencc_profile,
                  };
                  void saveExtensions(extensions, "输出字形设置已保存，重启引擎后生效");
                }}
              >
                <option value="unchanged">保持原文</option>
                <option value="s2t">繁体</option>
                <option value="t2s">简体</option>
              </select>
            </label>
          </div>
        </section>
      </div>
      <aside className="overview-rail">
        <section className="rail-panel"><div className="rail-heading"><strong>隐私边界</strong><span>本机处理</span></div><p className="rail-copy">Yivacy 不联网。输入内容只在当前会话内存中处理，学习数据保存在本机用户目录。</p><button className="text-button" onClick={() => setActiveSection("system")}>管理数据 <ArrowForwardOutlinedIcon fontSize="inherit" /></button></section>
        <section className="rail-panel"><div className="rail-heading"><strong>输入方案</strong><span>全拼</span></div><div className="rail-detail"><span>已安装词库</span><strong>{settings.dictionaries.length}</strong></div><div className="rail-detail"><span>永久层</span><strong>{dictionaryCounts?.permanent_count.toLocaleString() ?? "—"}</strong></div><div className="rail-detail"><span>调频层</span><strong>{dictionaryCounts?.frequency_count.toLocaleString() ?? "—"}</strong></div></section>
        <button className="sync-callout" onClick={() => { void refresh(); void refreshEngineStatus(); }}><span><RefreshOutlinedIcon fontSize="inherit" /></span><div><strong>刷新设置状态</strong><small>从本地设置服务重新读取当前状态</small></div><b><ArrowForwardOutlinedIcon fontSize="inherit" /></b></button>
      </aside>
    </div>
  );
}
