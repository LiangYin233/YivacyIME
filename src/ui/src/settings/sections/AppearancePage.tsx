import CheckCircleRoundedIcon from "@mui/icons-material/CheckCircleRounded";
import { useEffect, useRef, useState } from "react";
import type { CandidateUiConfig } from "../../types";
import { candidateAppearanceStyle, DEFAULT_CANDIDATE_UI } from "../../candidate/appearance";
import { CANDIDATE_THEMES } from "../../themes";
import { useSettings } from "../store";

const durations = [
  { key: "enter_ms", label: "入场动画", max: 2000 },
  { key: "exit_ms", label: "退场动画", max: 2000 },
  { key: "highlight_ms", label: "高亮过渡", max: 1000 },
] as const;

export function AppearancePage() {
  const { settings, update } = useSettings();
  const [draft, setDraft] = useState<CandidateUiConfig>(settings.candidate_ui);
  const [saving, setSaving] = useState(false);
  const [previewKey, setPreviewKey] = useState(0);
  const previousSaved = useRef(settings.candidate_ui);
  useEffect(() => {
    const previous = previousSaved.current;
    previousSaved.current = settings.candidate_ui;
    setDraft((current) => JSON.stringify(current) === JSON.stringify(previous) ? settings.candidate_ui : current);
  }, [settings.candidate_ui]);
  const changed = JSON.stringify(draft) !== JSON.stringify(settings.candidate_ui);
  const save = async () => {
    setSaving(true);
    try {
      await update("settings_set_candidate_ui", { config: draft }, (state) => {
        state.candidate_ui = draft;
      }, "候选框外观已保存并生效");
    } finally { setSaving(false); }
  };
  return <div className="page-stack">
    <section className="panel">
      <div className="panel-heading"><div><h2>配色与动画</h2></div>
        <button className="text-button" disabled={saving} onClick={() => setDraft({ ...DEFAULT_CANDIDATE_UI })}>恢复默认值</button>
      </div>
      <p className="panel-note">修改后可在下方预览，保存后立即应用到候选窗口。动画时间设为 0 可关闭对应动画；系统的减少动态效果设置优先生效。</p>
      <fieldset className="appearance-fields" disabled={saving}>
        <legend className="sr-only">候选框外观配置</legend>
        <div className="theme-field">
          <div className="theme-heading">
            <strong id="candidate-theme-heading">配色方案</strong>
            <small>候选窗口背景、文字与高亮颜色</small>
          </div>
          <div className="theme-grid" role="radiogroup" aria-labelledby="candidate-theme-heading">
            {CANDIDATE_THEMES.map((theme) => {
              const selected = draft.theme === theme.id;
              return <label className={`theme-card${selected ? " selected" : ""}`} key={theme.id} data-candidate-theme={theme.id}>
                <input type="radio" name="candidate-theme" value={theme.id} checked={selected}
                  onChange={() => setDraft({ ...draft, theme: theme.id })} />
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
        </div>
        <div className="setting-list">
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
      <div className="appearance-preview" style={candidateAppearanceStyle(draft)} data-candidate-theme={draft.theme}>
        <div className="candidate-frame candidate-entering" key={previewKey}>
          <section className="candidate-surface" aria-label="候选框外观预览"><div className="candidate-toolbar">
            <ol className="candidate-list">{["你好", "您好", "你"].map((text, index) => <li className={`candidate-row${index === 0 ? " selected" : ""}`} key={text}>
              <span className="ordinal">{index + 1}.</span><span className="candidate-kind">{index === 2 ? "字" : "词"}</span><span className="text">{text}</span>
            </li>)}</ol><span className="page-indicator">1 / 2</span>
          </div></section>
        </div>
      </div>
    </section>
  </div>;
}
