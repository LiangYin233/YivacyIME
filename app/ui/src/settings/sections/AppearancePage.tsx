import CheckCircleRoundedIcon from "@mui/icons-material/CheckCircleRounded";
import ChevronLeftRoundedIcon from "@mui/icons-material/ChevronLeftRounded";
import ChevronRightRoundedIcon from "@mui/icons-material/ChevronRightRounded";
import { useLayoutEffect, useRef, useState } from "react";
import { candidateListBudget, computePageStarts, measureRowWidths } from "../../candidate/layout";
import {
  MAX_CANDIDATES_PER_PAGE,
  MAX_CANDIDATE_ANIMATION_MS,
  MAX_CANDIDATE_HIGHLIGHT_MS,
  MIN_CANDIDATES_PER_PAGE,
} from "../../runtimeContracts";
import type { CandidateLayout, CandidateTagConfig, CandidateUiConfig } from "../../types";
import {
  CANDIDATE_COLOR_KEYS,
  CANDIDATE_THEMES,
  candidateAppearanceStyle,
  candidateThemeForColors,
  candidateThemeStyle,
  DEFAULT_CANDIDATE_UI,
  type CandidateColorMode,
} from "../../candidate/appearance";
import { useSystemColorMode } from "../../candidate/useCandidateAppearance";
import { SettingsSelect } from "../components/SettingsSelect";
import { useSettings } from "../store";
import { resolveEffectiveColorMode } from "../theme";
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

const PREVIEW_CANDIDATES = ["你好", "您好", "你", "拟好", "霓虹", "泥好", "逆号", "倪好", "妮好"];

function CandidatePreview({ draft, colorMode }: { draft: CandidateUiConfig; colorMode: CandidateColorMode }) {
  const { layout, candidates_per_page: limit } = draft;
  const measure = useRef<HTMLOListElement>(null);
  const preview = useRef<HTMLDivElement>(null);
  const [page, setPage] = useState(0);
  const [starts, setStarts] = useState([0, limit]);
  useLayoutEffect(() => {
    const viewport = preview.current!;
    let width = viewport.clientWidth;
    const resize = () => {
      const budget = layout === "horizontal" ? candidateListBudget(width) : undefined;
      setStarts(computePageStarts(measureRowWidths(measure.current), budget, limit));
      setPage(0);
    };
    resize();
    const observer = new ResizeObserver(([entry]) => {
      if (entry.contentRect.width !== width) {
        width = entry.contentRect.width;
        resize();
      }
    });
    observer.observe(viewport);
    return () => observer.disconnect();
  }, [layout, limit]);
  const row = (text: string, index: number) => (
    <li className={`candidate-row${index === 0 ? " selected" : ""}`} key={text}>
      <span className="ordinal">{index + 1}.</span><span className="text">{text}</span>
    </li>
  );
  return (
    <div className="appearance-preview" ref={preview} style={candidateAppearanceStyle(draft, colorMode)}>
      <ol className="candidate-measure" aria-hidden="true" ref={measure}>{PREVIEW_CANDIDATES.map(row)}</ol>
      <div className="candidate-frame candidate-entering">
        <section className="candidate-surface" data-layout={layout} aria-label="候选框外观预览">
          <div className="candidate-toolbar">
            <ol className="candidate-list">{PREVIEW_CANDIDATES.slice(starts[page], starts[page + 1]).map(row)}</ol>
            <div className="candidate-page-controls">
              <button type="button" className="candidate-page-button" aria-label="预览上一页" disabled={page === 0} onClick={() => setPage(page - 1)}>
                <ChevronLeftRoundedIcon aria-hidden="true" fontSize="small" />
              </button>
              <span className="page-indicator">{page + 1} / {starts.length - 1}</span>
              <button type="button" className="candidate-page-button" aria-label="预览下一页" disabled={page === starts.length - 2} onClick={() => setPage(page + 1)}>
                <ChevronRightRoundedIcon aria-hidden="true" fontSize="small" />
              </button>
            </div>
          </div>
        </section>
      </div>
    </div>
  );
}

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
  const { settings, update, appearanceDraft: edits, setAppearanceDraft: setEdits } = useSettings();
  const saved = settings.candidate_ui;
  const draft = edits ?? saved;
  const changed = !sameCandidateUi(draft, saved);
  const setDraft = (next: CandidateUiConfig) => setEdits(sameCandidateUi(next, saved) ? null : next);
  const [saving, runPending] = usePendingAction();
  const [previewKey, setPreviewKey] = useState(0);
  const systemColorMode = useSystemColorMode();
  const [colorMode, setColorMode] = useState<CandidateColorMode>(() => (
    resolveEffectiveColorMode(settings.settings_theme, systemColorMode)
  ));
  const colorKey = colorMode === "dark" ? "dark_colors" : "colors";
  const lightTheme = candidateThemeForColors(draft.colors);
  const darkTheme = candidateThemeForColors(draft.dark_colors);
  const selectedTheme = colorMode === "dark" ? darkTheme : lightTheme;
  const customColors = selectedTheme === undefined;
  const save = () => runPending(async () => {
    const config = { ...draft, candidate_menu_enabled: saved.candidate_menu_enabled };
    if (await update({ type: "ui", candidate_ui: config }, "候选框外观已保存并生效", { optimistic: false })) {
      setEdits(null);
    }
  });
  return <div className="appearance-layout">
    <section className="panel appearance-preview-panel">
      <div className="panel-heading">
        <div><h2>候选框实时预览</h2><p className="appearance-panel-description">按预览区宽度自动分页</p></div>
        <button className="text-button" onClick={() => setPreviewKey((key) => key + 1)}>重播动画</button>
      </div>
      <CandidatePreview key={previewKey} draft={draft} colorMode={colorMode} />
    </section>
    <section className="panel appearance-settings-panel">
      <div className="panel-heading"><div><h2>外观设置</h2></div>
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
          {durations.map(({ key, label, max }) => <label className="setting-line" key={key}>
            <span><strong>{label}</strong><small>0–{max} 毫秒</small></span>
            <span className="appearance-duration"><input type="number" min={0} max={max} step={1} value={draft[key]}
              onChange={(event) => {
                const value = event.target.valueAsNumber;
                setDraft({ ...draft, [key]: Number.isFinite(value) ? Math.min(max, Math.max(0, Math.round(value))) : 0 });
              }} /></span>
          </label>)}
        </div>
        <div className="setting-line shortcut-setting appearance-tag-setting">
          <span><strong>候选标签显示</strong><small>来源、模型与纠错标签；每次更改后立即保存并生效</small></span>
          <div className="appearance-tag-controls">
            <span className="appearance-save-mode appearance-save-mode--instant">即时生效</span>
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
                        void update(
                          { type: "ui", candidate_tags },
                          "候选标签设置已保存并生效",
                        );
                      }}
                    />
                    <span>{option.label}</span>
                  </label>
                );
              })}
            </div>
          </div>
        </div>
      </fieldset>
      <div className="appearance-actions">
        <div className="appearance-save-status" role="status" aria-live="polite">
          {changed ? "有未保存的更改" : "所有更改已保存"}
        </div>
        <div className="appearance-action-buttons">
          <button className="secondary-button" disabled={!changed || saving} onClick={() => setEdits(null)}>取消</button>
          <button className="primary-button" disabled={!changed || saving} aria-busy={saving} onClick={() => void save()}>{saving ? "正在保存…" : "保存外观"}</button>
        </div>
      </div>
    </section>
  </div>;
}
