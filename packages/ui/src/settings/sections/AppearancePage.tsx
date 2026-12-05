import CheckCircleRoundedIcon from "@mui/icons-material/CheckCircleRounded";
import { useState } from "react";
import {
  MAX_CANDIDATES_PER_PAGE,
  MAX_CANDIDATE_ANIMATION_MS,
  MAX_CANDIDATE_HIGHLIGHT_MS,
  MIN_CANDIDATES_PER_PAGE,
} from "../../runtimeContracts";
import type { CandidateLayout, CandidateTagConfig, CandidateUiConfig } from "../../types";
import {
  CANDIDATE_COLOR_KEYS,
  candidateAppearanceStyle,
  candidateThemeForColors,
  candidateThemeStyle,
  DEFAULT_CANDIDATE_UI,
  type CandidateColorMode,
} from "../../candidate/appearance";
import { CANDIDATE_THEMES } from "../../themes";
import { SettingsSelect } from "../components/SettingsSelect";
import { useSettings } from "../store";
import { usePendingAction } from "../usePendingAction";

const CANDIDATE_TAG_OPTIONS: { id: keyof CandidateTagConfig; label: string }[] = [
  { id: "gram", label: "gram" },
  { id: "user", label: "user" },
  { id: "onnx", label: "onnx" },
  { id: "correction", label: "纠错" },
];

const durations = [
  { key: "enter_ms", label: "入场动画", max: MAX_CANDIDATE_ANIMATION_MS },
  { key: "exit_ms", label: "退场动画", max: MAX_CANDIDATE_ANIMATION_MS },
  { key: "highlight_ms", label: "高亮过渡", max: MAX_CANDIDATE_HIGHLIGHT_MS },
] as const;

function sameCandidateUi(left: CandidateUiConfig, right: CandidateUiConfig): boolean {
  return left.layout === right.layout
    && left.candidates_per_page === right.candidates_per_page
    && left.enter_ms === right.enter_ms
    && left.exit_ms === right.exit_ms
    && left.highlight_ms === right.highlight_ms
    && CANDIDATE_COLOR_KEYS.every((key) => left.colors[key] === right.colors[key]
      && left.dark_colors[key] === right.dark_colors[key]);
}

export function AppearancePage() {
  const { settings, update } = useSettings();
  const [edits, setEdits] = useState<CandidateUiConfig | null>(null);
  const saved = settings.candidate_ui;
  const draft = edits ?? saved;
  const changed = !sameCandidateUi(draft, saved);
  const setDraft = (next: CandidateUiConfig) => setEdits(sameCandidateUi(next, saved) ? null : next);
  const [saving, runPending] = usePendingAction();
  const [previewKey, setPreviewKey] = useState(0);
  const [colorMode, setColorMode] = useState<CandidateColorMode>("light");
  const colorKey = colorMode === "dark" ? "dark_colors" : "colors";
  const lightTheme = candidateThemeForColors(draft.colors);
  const darkTheme = candidateThemeForColors(draft.dark_colors);
  const selectedTheme = colorMode === "dark" ? darkTheme : lightTheme;
  const customColors = selectedTheme === undefined;
  const save = () => runPending(async () => {
    if (await update({ type: "candidate_ui", config: draft }, "候选框外观已保存并生效")) {
      setEdits(null);
    }
  });
  return <div className="page-stack">
    <section className="panel">
      <div className="panel-heading"><div><h2>候选显示与外观</h2></div>
        <button className="text-button" disabled={saving} onClick={() => setDraft({
          ...DEFAULT_CANDIDATE_UI,
          colors: lightTheme ? DEFAULT_CANDIDATE_UI.colors : draft.colors,
          dark_colors: darkTheme ? DEFAULT_CANDIDATE_UI.dark_colors : draft.dark_colors,
        })}>{lightTheme && darkTheme ? "恢复默认值" : "恢复其他默认项"}</button>
      </div>
      <fieldset className="appearance-fields" disabled={saving}>
        <legend className="sr-only">候选框外观配置</legend>
        <div className="theme-field">
          <div className="theme-heading">
            <span>
              <strong id="candidate-theme-heading">配色方案</strong>
              <small>候选框跟随系统明暗模式，可分别配置主题</small>
            </span>
            <SettingsSelect id="candidate-color-mode" aria-label="主题适用模式" width="compact" value={colorMode}
              onChange={(event) => setColorMode(event.currentTarget.value as CandidateColorMode)}>
              <option value="light">浅色模式</option>
              <option value="dark">深色模式</option>
            </SettingsSelect>
          </div>
          <div className={`theme-picker${customColors ? " is-locked" : ""}`}>
            <div className="theme-grid" role="radiogroup" aria-labelledby="candidate-theme-heading" aria-disabled={customColors}>
              {CANDIDATE_THEMES.map((theme) => {
                const selected = selectedTheme?.id === theme.id;
                return <label className={`theme-card${selected ? " selected" : ""}`} key={theme.id}
                  style={candidateThemeStyle(theme)}>
                  <input type="radio" name="candidate-theme" value={theme.id} checked={selected} disabled={customColors}
                    onChange={() => setDraft({ ...draft, [colorKey]: theme.colors })} />
                  <span className="theme-band" aria-hidden="true"><span /><span /><span /></span>
                  <span className="theme-card-footer">
                    <span className="theme-card-label">
                      <span className="theme-card-name">{theme.name}</span>
                      <span className="theme-card-en">{theme.en}</span>
                    </span>
                    {selected ? <CheckCircleRoundedIcon className="theme-card-check" fontSize="inherit" aria-hidden="true" /> : null}
                  </span>
                </label>;
              })}
            </div>
            {customColors ? <div className="theme-picker-overlay" role="note">
              <strong>当前使用自定义配色</strong>
              <span>主题切换已锁定。编辑数据目录 ui.json 中的 candidate_ui.{colorKey} 并重启 YivacyIME 后生效。</span>
            </div> : null}
          </div>
        </div>
        <div className="setting-list">
          <label className="setting-line" htmlFor="candidate-layout">
            <span><strong>候选排列</strong></span>
            <SettingsSelect id="candidate-layout" width="compact" value={draft.layout}
              onChange={(event) => setDraft({ ...draft, layout: event.currentTarget.value as CandidateLayout })}>
              <option value="horizontal">横排</option>
              <option value="vertical">竖排</option>
            </SettingsSelect>
          </label>
          <label className="setting-line" htmlFor="candidates-per-page">
            <span><strong>每页候选上限</strong><small>窗口空间不足时提前分页</small></span>
            <SettingsSelect id="candidates-per-page" width="compact" value={draft.candidates_per_page}
              onChange={(event) => setDraft({ ...draft, candidates_per_page: Number(event.currentTarget.value) })}>
              {Array.from(
                { length: MAX_CANDIDATES_PER_PAGE - MIN_CANDIDATES_PER_PAGE + 1 },
                (_, index) => index + MIN_CANDIDATES_PER_PAGE,
              ).map((count) => <option key={count} value={count}>{count} 个</option>)}
            </SettingsSelect>
          </label>
          <div className="setting-line shortcut-setting">
            <span><strong>候选标签显示</strong><small>选择要显示的来源、模型与纠错标签，勾选后即时保存</small></span>
            <div className="checkbox-group" role="group" aria-label="候选标签显示">
              {CANDIDATE_TAG_OPTIONS.map((option) => {
                const id = `candidate-tag-${option.id}`;
                return (
                  <label className="checkbox-pill" htmlFor={id} key={option.id}>
                    <input
                      id={id}
                      type="checkbox"
                      checked={settings.candidate_tags[option.id]}
                      onChange={(event) => {
                        const candidate_tags = {
                          ...settings.candidate_tags,
                          [option.id]: event.currentTarget.checked,
                        };
                        void runPending(() => update(
                          { type: "candidate_tags", candidate_tags },
                          "候选标签设置已保存并生效",
                        ));
                      }}
                    />
                    <span>{option.label}</span>
                  </label>
                );
              })}
            </div>
          </div>
          {durations.map(({ key, label, max }) => <label className="setting-line" key={key}>
            <span><strong>{label}</strong><small>0–{max} 毫秒</small></span>
            <span className="appearance-duration"><input type="number" min={0} max={max} step={1} value={draft[key]}
              onChange={(event) => {
                const value = event.target.valueAsNumber;
                setDraft({ ...draft, [key]: Number.isFinite(value) ? Math.min(max, Math.max(0, Math.round(value))) : 0 });
              }} /><span>ms</span></span>
          </label>)}
        </div>
      </fieldset>
      <div className="appearance-actions"><button className="primary-button" disabled={!changed || saving} aria-busy={saving} onClick={() => void save()}>{saving ? "正在保存…" : "保存外观"}</button>
        <span className="panel-meta">{changed ? "有未保存的更改" : "已保存"}</span></div>
    </section>
    <section className="panel">
      <div className="panel-heading"><div><h2>候选框预览</h2></div><button className="text-button" onClick={() => setPreviewKey((key) => key + 1)}>重播入场动画</button></div>
      <div className="appearance-preview" style={candidateAppearanceStyle(draft, colorMode)}>
        <div className="candidate-frame candidate-entering" key={previewKey}>
          <section className="candidate-surface" data-layout={draft.layout} aria-label="候选框外观预览"><div className="candidate-toolbar">
            <ol className="candidate-list">{["你好", "您好", "你"].slice(0, draft.candidates_per_page).map((text, index) => <li className={`candidate-row${index === 0 ? " selected" : ""}`} key={text}>
              <span className="ordinal">{index + 1}.</span><span className="text">{text}</span>
            </li>)}</ol><span className="page-indicator">1 / {Math.ceil(3 / draft.candidates_per_page)}</span>
          </div></section>
        </div>
      </div>
    </section>
  </div>;
}
