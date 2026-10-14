import type { CandidatePreference } from "../../types";
import { useSettings } from "../store";

const preferenceOptions: {
  value: CandidatePreference;
  title: string;
  description: string;
  quota: string;
}[] = [
  { value: "balanced", title: "均衡", description: "句子、词语和单字保持均衡展示。", quota: "句 3 · 词 32 · 字 29" },
  { value: "sentence_first", title: "整句优先", description: "增加完整句子的名额，适合连续输入。", quota: "句 5 · 词 24 · 字 35" },
  { value: "word_character_first", title: "词字优先", description: "减少整句名额，增加词语和单字选择。", quota: "句 1 · 词 32 · 字 31" },
];

export function DecodingPage() {
  const { settings, update } = useSettings();
  const save = (candidatePreference: CandidatePreference, userContextWeightPercent: number, boundaryPenaltyUnits: number) => {
    void update(
      "settings_set_decode_preferences",
      { candidatePreference, userContextWeightPercent, boundaryPenaltyUnits },
      (draft) => {
        draft.candidate_preference = candidatePreference;
        draft.user_context_weight_percent = userContextWeightPercent;
        draft.boundary_penalty_units = boundaryPenaltyUnits;
      },
      "拼句与候选设置已保存，重启引擎后生效",
    );
  };

  return (
    <div className="page-stack">
      <section className="panel">
        <div className="panel-heading"><div><h2>候选偏好</h2></div><span className="panel-meta">总数最多 64</span></div>
        <p className="panel-note">偏好模式只调整句子、词语和单字的名额，不改变路径评分。每类仍按内部确定性规则筛选，再合并为统一顺序。</p>
        <div className="decode-preference-grid" role="radiogroup" aria-label="候选偏好模式">
          {preferenceOptions.map((option) => (
            <label className={`decode-preference-card ${settings.candidate_preference === option.value ? "selected" : ""}`} key={option.value}>
              <input
                type="radio"
                name="candidate-preference"
                value={option.value}
                checked={settings.candidate_preference === option.value}
                onChange={() => save(option.value, settings.user_context_weight_percent, settings.boundary_penalty_units)}
              />
              <span className="decode-preference-title">{option.title}</span>
              <span className="decode-preference-description">{option.description}</span>
              <span className="decode-preference-quota">{option.quota}</span>
            </label>
          ))}
        </div>
      </section>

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
                  onChange={(event) => save(settings.candidate_preference, event.currentTarget.valueAsNumber, settings.boundary_penalty_units)}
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
                  onChange={(event) => save(settings.candidate_preference, settings.user_context_weight_percent, event.currentTarget.valueAsNumber)}
                />
                <output className="correction-value" htmlFor="boundary-penalty">{settings.boundary_penalty_units}</output>
              </div>
              <div className="correction-scale" aria-hidden="true"><span>多切词</span><span>少切词</span></div>
            </div>
          </label>
        </div>
      </section>
    </div>
  );
}
