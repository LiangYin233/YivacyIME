import ContentCopyOutlinedIcon from "@mui/icons-material/ContentCopyOutlined";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";

export function SystemPage() {
  const { settings, update, clearUserData, showToast } = useSettings();

  const copyDataDirectory = async () => {
    try {
      await navigator.clipboard.writeText(settings.data_dir);
      showToast("数据目录已复制");
    } catch {
      const input = document.createElement("textarea");
      input.value = settings.data_dir;
      input.style.position = "fixed";
      input.style.opacity = "0";
      document.body.append(input);
      input.select();
      const copied = document.execCommand("copy");
      input.remove();
      showToast(copied ? "数据目录已复制" : "无法访问剪贴板，请手动复制数据目录", copied ? "success" : "error");
    }
  };

  return (
    <div className="page-stack">
      <section className="panel">
        <div className="panel-heading"><div><h2>数据与隐私</h2></div></div>
        <p className="panel-note">引擎设置保存在本机，重启引擎后生效。</p>
        <div className="setting-list">
          <div className="setting-line">
            <span><strong>启用个性化学习</strong><small>只记录成功提交的候选</small></span>
            <Toggle id="system-learning-toggle" checked={settings.learning_enabled} onChange={(enabled) => void update("settings_set_learning", { enabled }, (draft) => { draft.learning_enabled = enabled; }, enabled ? "个性化学习已开启，重启引擎后生效" : "个性化学习已关闭，重启引擎后生效")} />
          </div>
          <label className="setting-line" htmlFor="max-correction-edits">
            <span><strong>拼音错拼纠正</strong><small>0 关闭，默认 1，最多 2 处同行邻键替换；重启引擎生效</small></span>
            <input
              id="max-correction-edits"
              type="number"
              min={0}
              max={2}
              step={1}
              value={settings.max_correction_edits}
              onChange={(event) => {
                const maxCorrectionEdits = event.currentTarget.valueAsNumber;
                if (!Number.isInteger(maxCorrectionEdits) || maxCorrectionEdits < 0 || maxCorrectionEdits > 2) return;
                void update("settings_set_max_correction_edits", { maxCorrectionEdits }, (draft) => {
                  draft.max_correction_edits = maxCorrectionEdits;
                }, "拼音错拼纠正设置已保存，重启引擎后生效");
              }}
            />
          </label>
          <div className="setting-line">
            <span><strong>数据目录</strong><small>{settings.data_dir}</small></span>
            <button className="row-menu" title="复制数据目录" aria-label="复制数据目录" onClick={() => void copyDataDirectory()}><ContentCopyOutlinedIcon fontSize="inherit" /></button>
          </div>
          <label className="setting-line">
            <span><strong>日志级别</strong><small>日志不含输入原文</small></span>
            <select id="log-level" value={settings.log_level} onChange={(event) => {
              const level = event.target.value;
              void update("settings_set_log_level", { level }, (draft) => { draft.log_level = level; }, "日志级别已保存，重启引擎后生效");
            }}>
              <option value="error">仅错误</option>
              <option value="warn">警告</option>
              <option value="info">信息</option>
            </select>
          </label>
        </div>
      </section>
      <section className="danger-zone">
        <div><h2>重置用户数据</h2><p>删除当前方案的学习词条，操作前建议先导出备份。</p></div>
        <button className="danger-button" onClick={() => void clearUserData()}>重置数据</button>
      </section>
    </div>
  );
}
