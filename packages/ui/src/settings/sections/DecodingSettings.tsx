import { useEffect, useMemo, useRef, useState } from "react";
import { useSettings } from "../store";

export function DecodingSettings() {
  const { settings, update } = useSettings();
  const saved = useMemo(() => ({
    userContextWeightPercent: settings.user_context_weight_percent,
    boundaryPenaltyUnits: settings.boundary_penalty_units,
  }), [settings.user_context_weight_percent, settings.boundary_penalty_units]);
  const [draft, setDraft] = useState(saved);
  const [saving, setSaving] = useState(false);
  const previousSaved = useRef(saved);
  useEffect(() => {
    const previous = previousSaved.current;
    previousSaved.current = saved;
    setDraft((current) => current.userContextWeightPercent === previous.userContextWeightPercent
      && current.boundaryPenaltyUnits === previous.boundaryPenaltyUnits ? saved : current);
  }, [saved]);
  const changed = draft.userContextWeightPercent !== saved.userContextWeightPercent
    || draft.boundaryPenaltyUnits !== saved.boundaryPenaltyUnits;
  const save = async () => {
    setSaving(true);
    try {
      await update(
        "settings_set_decode_preferences",
        draft,
        (state) => {
          state.user_context_weight_percent = draft.userContextWeightPercent;
          state.boundary_penalty_units = draft.boundaryPenaltyUnits;
        },
        "评分设置已保存，重启引擎后生效",
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="panel">
      <div className="panel-heading"><div><h2>高级评分</h2></div></div>
      <fieldset className="decode-fields" disabled={saving}>
        <legend className="sr-only">高级评分配置</legend>
        <div className="setting-list decode-setting-list">
          <label className="setting-line correction-setting" htmlFor="user-context-weight">
            <span><strong>用户上下文权重</strong><small>根据已提交词序调整相邻词的路径分数；设为 0 可停用</small></span>
            <div className="correction-control">
              <div className="correction-slider-row">
                <input
                  id="user-context-weight"
                  className="correction-slider"
                  type="range"
                  min={0}
                  max={50}
                  step={1}
                  value={draft.userContextWeightPercent}
                  aria-label="用户上下文权重"
                  aria-valuetext={`${draft.userContextWeightPercent}%`}
                  onChange={(event) => {
                    const value = event.currentTarget.valueAsNumber;
                    setDraft((current) => ({ ...current, userContextWeightPercent: value }));
                  }}
                />
                <output className="correction-value" htmlFor="user-context-weight">{draft.userContextWeightPercent}%</output>
              </div>
              <div className="correction-scale" aria-hidden="true"><span>0%</span><span>50%</span></div>
            </div>
          </label>
          <label className="setting-line correction-setting" htmlFor="boundary-penalty">
            <span><strong>分词倾向</strong><small>边界惩罚越高越倾向少切词；设为 0 时不惩罚边界</small></span>
            <div className="correction-control">
              <div className="correction-slider-row">
                <input
                  id="boundary-penalty"
                  className="correction-slider"
                  type="range"
                  min={0}
                  max={64}
                  step={1}
                  value={draft.boundaryPenaltyUnits}
                  aria-label="分词边界惩罚"
                  aria-valuetext={`${draft.boundaryPenaltyUnits} 单位`}
                  onChange={(event) => {
                    const value = event.currentTarget.valueAsNumber;
                    setDraft((current) => ({ ...current, boundaryPenaltyUnits: value }));
                  }}
                />
                <output className="correction-value" htmlFor="boundary-penalty">{draft.boundaryPenaltyUnits}</output>
              </div>
              <div className="correction-scale" aria-hidden="true"><span>多切词</span><span>少切词</span></div>
            </div>
          </label>
        </div>
      </fieldset>
      <div className="decode-actions">
        <button className="primary-button" disabled={!changed || saving} aria-busy={saving} onClick={() => void save()}>{saving ? "正在保存…" : "保存评分设置"}</button>
        <span className="panel-meta">{changed ? "有未保存的更改" : "已保存"}</span>
      </div>
    </section>
  );
}
