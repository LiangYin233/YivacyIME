import { useSettings } from "../store";

export function DecodingSettings() {
  const { settings, update } = useSettings();
  const save = (userContextWeightPercent: number, boundaryPenaltyUnits: number) => {
    void update(
      "settings_set_decode_preferences",
      { userContextWeightPercent, boundaryPenaltyUnits },
      (draft) => {
        draft.user_context_weight_percent = userContextWeightPercent;
        draft.boundary_penalty_units = boundaryPenaltyUnits;
      },
      "评分设置已保存，重启引擎后生效",
    );
  };

  return (
    <section className="panel">
      <div className="panel-heading"><div><h2>高级评分</h2></div><span className="panel-meta">独立生效</span></div>
      <p className="panel-note">评分设置会与词典分数和 Octagram 搭配分数共同排序。更改后重启引擎生效。</p>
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
                value={settings.user_context_weight_percent}
                aria-label="用户上下文权重"
                aria-valuetext={`${settings.user_context_weight_percent}%`}
                onChange={(event) => save(event.currentTarget.valueAsNumber, settings.boundary_penalty_units)}
              />
              <output className="correction-value" htmlFor="user-context-weight">{settings.user_context_weight_percent}%</output>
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
                value={settings.boundary_penalty_units}
                aria-label="分词边界惩罚"
                aria-valuetext={`${settings.boundary_penalty_units} 单位`}
                onChange={(event) => save(settings.user_context_weight_percent, event.currentTarget.valueAsNumber)}
              />
              <output className="correction-value" htmlFor="boundary-penalty">{settings.boundary_penalty_units}</output>
            </div>
            <div className="correction-scale" aria-hidden="true"><span>多切词</span><span>少切词</span></div>
          </div>
        </label>
      </div>
    </section>
  );
}
