import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import DeleteSweepOutlinedIcon from "@mui/icons-material/DeleteSweepOutlined";
import LockOutlinedIcon from "@mui/icons-material/LockOutlined";
import MemoryOutlinedIcon from "@mui/icons-material/MemoryOutlined";
import RefreshOutlinedIcon from "@mui/icons-material/RefreshOutlined";
import VerifiedUserOutlinedIcon from "@mui/icons-material/VerifiedUserOutlined";
import WifiOffOutlinedIcon from "@mui/icons-material/WifiOffOutlined";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";
import { SettingsSelect } from "../components/SettingsSelect";
import { usePendingAction } from "../usePendingAction";
import type { AbbreviationPresetId, OpenCcProfile, PagingShortcutId, ToggleShortcutKeyId } from "../../types";

const PRIVACY_GUARANTEES = [
  {
    Icon: WifiOffOutlinedIcon,
    title: "零联网通信",
    detail: "不包含联网或遥测模块，仅通过本机命名管道与本地引擎通信。",
  },
  {
    Icon: MemoryOutlinedIcon,
    title: "未上屏内容仅存内存",
    detail: "正在输入的拼音与未提交候选只在当前会话内存中处理，不写入日志或词库。",
  },
  {
    Icon: LockOutlinedIcon,
    title: "密码框自动隔离",
    detail: "遵循 Windows 安全输入模式，密码框等受限区域内自动暂停中文接管。",
  },
  {
    Icon: DeleteSweepOutlinedIcon,
    title: "学习与数据完全可控",
    detail: "仅记录本地词频与自造词，可随时关闭学习或导出、清空用户词典。",
  },
] as const;

const OPENCC_OPTION_GROUPS: { label: string; options: { value: OpenCcProfile; label: string }[] }[] = [
  {
    label: "简体中文出发",
    options: [
      { value: "s2t", label: "简体 → 繁体" },
      { value: "s2tw", label: "简体 → 台湾正体" },
      { value: "s2twp", label: "简体 → 台湾正体（含惯用词）" },
      { value: "s2hk", label: "简体 → 香港繁体" },
      { value: "s2hkp", label: "简体 → 香港繁体（含惯用词）" },
    ],
  },
  {
    label: "繁体中文出发",
    options: [
      { value: "t2s", label: "繁体 → 简体" },
      { value: "t2tw", label: "繁体 → 台湾正体" },
      { value: "t2twp", label: "繁体 → 台湾正体（含惯用词）" },
      { value: "t2hk", label: "繁体 → 香港繁体" },
      { value: "t2hkp", label: "繁体 → 香港繁体（含惯用词）" },
    ],
  },
  {
    label: "台湾正体出发",
    options: [
      { value: "tw2s", label: "台湾正体 → 简体" },
      { value: "tw2sp", label: "台湾正体 → 简体（含惯用词）" },
      { value: "tw2t", label: "台湾正体 → 繁体" },
      { value: "tw2tp", label: "台湾正体 → 繁体（含惯用词）" },
    ],
  },
  {
    label: "香港繁体出发",
    options: [
      { value: "hk2s", label: "香港繁体 → 简体" },
      { value: "hk2sp", label: "香港繁体 → 简体（含惯用词）" },
      { value: "hk2t", label: "香港繁体 → 繁体" },
      { value: "hk2tp", label: "香港繁体 → 繁体（含惯用词）" },
    ],
  },
];

const TOGGLE_SHORTCUTS: { id: ToggleShortcutKeyId; label: string }[] = [
  { id: "left_shift", label: "左 Shift" },
  { id: "right_shift", label: "右 Shift" },
];

const PAGING_SHORTCUTS: { id: PagingShortcutId; label: string }[] = [
  { id: "page_up_down", label: "Page Up / Page Down" },
  { id: "minus_equals", label: "- / =" },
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
  const { settings, update, refresh, refreshEngineStatus, setActiveSection } = useSettings();
  const [savingInputPreference, runPending] = usePendingAction();

  const saveInputPreference = (...args: Parameters<typeof update>) =>
    runPending(() => update(...args));

  const saveExtensions = (
    extensions: typeof settings.extensions,
    message: string,
  ) => saveInputPreference({ type: "extensions", extensions }, message);

  const setPagingShortcut = async (id: PagingShortcutId, enabled: boolean) => {
    await saveInputPreference({ type: "paging_shortcut", id, enabled }, "翻页快捷键已保存，重启引擎后生效");
  };

  const setAbbreviation = async (id: AbbreviationPresetId, enabled: boolean) => {
    await saveInputPreference({ type: "abbreviation", id, enabled }, "简拼设置已保存，重启引擎后生效");
  };

  const setToggleShortcut = async (id: ToggleShortcutKeyId, enabled: boolean) => {
    const keys = withToggled(TOGGLE_SHORTCUTS, settings.toggle_input_shortcuts, id, enabled);
    await saveInputPreference({ type: "toggle_shortcuts", keys }, "切换快捷键已保存，重启引擎后生效");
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
              <ShortcutToggleGroup
                catalog={TOGGLE_SHORTCUTS}
                idPrefix="toggle-shortcut"
                ariaSuffix="切换中英文"
                value={settings.toggle_input_shortcuts}
                disabled={savingInputPreference}
                onChange={(id, enabled) => void setToggleShortcut(id, enabled)}
              />
            </div>
            {settings.custom_toggle_keys.length > 0 ? (
              <div className="setting-line">
                <span><strong>自定义切换键</strong><small>来自配置文件，修改需编辑 config.json</small></span>
                <div className="shortcut-custom-keys">{settings.custom_toggle_keys.join("、")}</div>
              </div>
            ) : null}
            <div className="setting-line shortcut-setting">
              <span><strong>候选翻页</strong><small>中文输入时使用，重启引擎后生效</small></span>
              <ShortcutToggleGroup
                catalog={PAGING_SHORTCUTS}
                idPrefix="paging-shortcut"
                ariaSuffix="翻页"
                value={settings.paging_shortcuts}
                disabled={savingInputPreference}
                onChange={(id, enabled) => void setPagingShortcut(id, enabled)}
              />
            </div>
          </div>
        </section>
        <section className="panel settings-card">
          <div className="panel-heading"><div><h2>输入行为</h2></div></div>
          <div className="setting-list">
            <ToggleLine
              id="learning-toggle"
              label="个性化学习"
              checked={settings.learning_enabled}
              onChange={(enabled) => void update({ type: "learning", enabled }, enabled ? "个性化学习已开启，重启引擎后生效" : "个性化学习已关闭，重启引擎后生效")}
            />
            <ToggleLine
              id="first-letter-abbreviation"
              label="首字母简拼"
              hint="例如 nh → 你好；重启引擎后生效"
              checked={settings.first_letter_abbreviation}
              disabled={savingInputPreference}
              onChange={(enabled) => void setAbbreviation("first_letter", enabled)}
            />
            <ToggleLine
              id="retroflex-abbreviation"
              label="zh / ch / sh 简拼"
              hint="使用双字母声母简拼；末尾拼音补全始终保留"
              checked={settings.retroflex_abbreviation}
              disabled={savingInputPreference}
              onChange={(enabled) => void setAbbreviation("retroflex", enabled)}
            />
            <ToggleLine
              id="emoji-enabled"
              label="表情联想"
              hint="完整词条匹配时显示 Emoji 候选；重启引擎后生效"
              checked={settings.extensions.emoji_enabled}
              disabled={savingInputPreference}
              onChange={(enabled) => {
                const extensions = { ...settings.extensions, emoji_enabled: enabled };
                void saveExtensions(extensions, "表情联想设置已保存，重启引擎后生效");
              }}
            />
            <ToggleLine
              id="symbol-enabled"
              label="符号联想"
              hint="完整词条匹配时显示符号候选；重启引擎后生效"
              checked={settings.extensions.symbol_enabled}
              disabled={savingInputPreference}
              onChange={(enabled) => {
                const extensions = { ...settings.extensions, symbol_enabled: enabled };
                void saveExtensions(extensions, "符号联想设置已保存，重启引擎后生效");
              }}
            />
            <label className="setting-line" htmlFor="opencc-profile">
              <span><strong>输出字形</strong><small>候选显示与上屏使用所选字形；重启引擎后生效</small></span>
              <SettingsSelect
                id="opencc-profile"
                width="wide"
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
                {OPENCC_OPTION_GROUPS.map((group) => (
                  <optgroup key={group.label} label={group.label}>
                    {group.options.map((option) => (
                      <option key={option.value} value={option.value}>{option.label}</option>
                    ))}
                  </optgroup>
                ))}
              </SettingsSelect>
            </label>
          </div>
        </section>
      </div>
      <aside className="overview-rail">
        <section className="rail-panel privacy-panel" aria-labelledby="privacy-heading">
          <div className="rail-heading">
            <div className="privacy-heading-title">
              <span className="privacy-heading-icon" aria-hidden="true"><VerifiedUserOutlinedIcon fontSize="inherit" /></span>
              <strong id="privacy-heading">隐私边界</strong>
            </div>
            <span>完全离线</span>
          </div>
          <p className="rail-copy">所有输入解码与词频学习均在你的电脑本地完成，绝不上传任何键入内容。</p>
          <ul className="privacy-list">
            {PRIVACY_GUARANTEES.map(({ Icon, title, detail }) => (
              <li className="privacy-item" key={title}>
                <span className="privacy-item-icon" aria-hidden="true"><Icon fontSize="inherit" /></span>
                <div className="privacy-item-copy">
                  <strong>{title}</strong>
                  <span>{detail}</span>
                </div>
              </li>
            ))}
          </ul>
          <div className={`privacy-state${settings.learning_enabled ? "" : " is-paused"}`}>
            <span className="privacy-state-dot" aria-hidden="true" />
            <span>{settings.learning_enabled ? "本机词频学习已开启（仅存本机）" : "本机词频学习已关闭（不记录新词频）"}</span>
          </div>
          <div className="privacy-actions">
            <button className="text-button" onClick={() => setActiveSection("user")}>
              查看 / 清空词典 <ArrowForwardOutlinedIcon fontSize="inherit" />
            </button>
            <button className="text-button" onClick={() => setActiveSection("system")}>
              数据目录 <ArrowForwardOutlinedIcon fontSize="inherit" />
            </button>
          </div>
        </section>
        <button className="sync-callout" onClick={() => { void refresh(); void refreshEngineStatus(); }}><span><RefreshOutlinedIcon fontSize="inherit" /></span><div><strong>刷新设置状态</strong><small>从本地设置服务重新读取当前状态</small></div><b><ArrowForwardOutlinedIcon fontSize="inherit" /></b></button>
      </aside>
    </div>
  );
}
