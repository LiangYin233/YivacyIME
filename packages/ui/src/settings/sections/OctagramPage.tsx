import HubOutlinedIcon from "@mui/icons-material/HubOutlined";
import InfoOutlinedIcon from "@mui/icons-material/InfoOutlined";
import type { OctagramModelItem } from "../../types";
import { useSettings } from "../store";
import { useOctagramImport } from "../useResourceImport";
import { FileImportSection } from "../components/FileImportSection";
import { Toggle } from "../components/Toggle";

export function OctagramPage() {
  const { settings, blocking, update, showToast } = useSettings();
  const busy = blocking !== null;
  const { accept, chooseOctagram, handlePreviewOctagram } = useOctagramImport(update, showToast);
  const models = settings.octagram_models;
  const enabledCount = models.filter((item) => item.enabled).length;

  const setEnabled = async (item: OctagramModelItem, enabled: boolean) => {
    await update(
      { type: "octagram_model_enabled", id: item.id, enabled },
      enabled ? "Octagram 模型已启用，请重启引擎后生效" : "Octagram 模型已停用，请重启引擎后生效",
    );
  };

  const removeModel = async (item: OctagramModelItem) => {
    if (!window.confirm(`确定移除“${item.name}”吗？模型文件将从本机删除；运行中的引擎会自动重启以释放文件。`)) return;
    await update(
      { type: "remove_octagram_model", id: item.id },
      "Octagram 模型已移除，设置已更新",
    );
  };

  return (
    <div className="page-stack">
      <section className="panel lm-card" aria-label="YivacyIME-LM 神经重排设置">
        <div className="lm-card-row">
          <div className="lm-card-copy">
            <h2>YivacyIME-LM 神经重排</h2>
            <p className="lm-card-desc">
              本地 INT8 量化语言模型，融合上下文语义与拼音特征对长句候选端侧精排；重启引擎后生效
            </p>
          </div>
          <Toggle
            id="reranker-enabled-toggle"
            ariaLabel="启用 YivacyIME-LM 神经重排"
            checked={settings.reranker_enabled}
            disabled={busy}
            onChange={(enabled) => {
              void update(
                { type: "reranker", enabled },
                enabled
                  ? "YivacyIME-LM 神经重排已开启，重启引擎后生效"
                  : "YivacyIME-LM 神经重排已关闭，重启引擎后生效",
              );
            }}
          />
        </div>
        <div className="lm-card-row lm-card-subrow">
          <div className="lm-card-copy">
            <strong>会话内连续上屏上下文</strong>
            <p className="lm-card-desc">
              结合同会话最近已上屏文字做端侧条件重排；重启引擎后生效
            </p>
          </div>
          <Toggle
            id="reranker-context-toggle"
            ariaLabel="神经重排会话内连续上屏上下文"
            checked={settings.reranker_context_enabled}
            disabled={busy || !settings.reranker_enabled}
            onChange={(enabled) => {
              void update(
                { type: "reranker_context", enabled },
                enabled
                  ? "神经重排连续上屏上下文已开启，重启引擎后生效"
                  : "神经重排连续上屏上下文已关闭，重启引擎后生效",
              );
            }}
          />
        </div>
      </section>

      <section className="panel table-panel octagram-panel" aria-label="已安装 Octagram 模型">
        <div className="lm-panel-header">
          <div className="lm-panel-heading">
            <h2>Octagram 搭配模型</h2>
            <div className="table-summary">
              <strong>{models.length}</strong> 个模型 <span>·</span> {enabledCount} 个已启用
            </div>
          </div>
          <FileImportSection
            label="导入模型"
            inputId="octagram-file-input"
            accept={accept}
            disabled={busy}
            onChoose={() => void chooseOctagram()}
            onPreviewFileSelected={handlePreviewOctagram}
          />
        </div>
        {models.length ? (
          <div className="octagram-list">
            {models.map((item) => (
              <OctagramModelRow
                key={item.id}
                item={item}
                disabled={busy}
                onToggle={(enabled) => void setEnabled(item, enabled)}
                onRemove={() => void removeModel(item)}
              />
            ))}
          </div>
        ) : (
          <div className="empty-state octagram-empty">
            <HubOutlinedIcon fontSize="large" />
            <strong>还没有导入搭配模型</strong>
            <span>导入 Rime::Grammar/1.0 `.gram` 文件后，可在这里切换当前模型。</span>
          </div>
        )}
        <div className="lm-panel-footer">
          <div className="lm-card-copy">
            <strong>会话内连续上屏上下文</strong>
            <p className="lm-card-desc">保留同会话已上屏文字作搭配前文；重启引擎后生效</p>
          </div>
          <Toggle
            id="octagram-context-toggle"
            ariaLabel="会话内连续上屏上下文"
            checked={settings.octagram_context_enabled}
            disabled={busy}
            onChange={(enabled) => {
              void update(
                { type: "octagram_context", enabled },
                enabled
                  ? "会话内连续上屏上下文已开启，重启引擎后生效"
                  : "会话内连续上屏上下文已关闭，重启引擎后生效",
              );
            }}
          />
        </div>
      </section>

      <section className="callout octagram-callout">
        <span className="callout-icon"><InfoOutlinedIcon fontSize="inherit" /></span>
        <div>
          <strong>双模型协同精排长句</strong>
          <p>Octagram 在解码期按词语搭配提升长句召回，YivacyIME-LM 在候选阶段进行端侧语义精排，两者均不修改词典内容。修改设置或切换模型后请重启引擎生效；删除 Octagram 模型时引擎会自动重启。</p>
        </div>
      </section>
    </div>
  );
}

function OctagramModelRow({
  item,
  disabled,
  onToggle,
  onRemove,
}: {
  item: OctagramModelItem;
  disabled: boolean;
  onToggle: (enabled: boolean) => void;
  onRemove: () => void;
}) {
  return (
    <div className={`octagram-row ${item.enabled ? "octagram-row-enabled" : ""}`}>
      <div className="octagram-symbol"><HubOutlinedIcon fontSize="inherit" /></div>
      <div className="octagram-main">
        <strong>{item.name}</strong>
        <span>{formatFileSize(item.bytes)}</span>
      </div>
      <span className={`octagram-status ${item.enabled ? "is-enabled" : ""}`}>{item.enabled ? "使用中" : "未启用"}</span>
      <Toggle ariaLabel={`${item.name} 启用 Octagram 模型`} checked={item.enabled} onChange={onToggle} disabled={disabled} className="compact-toggle" />
      <button className="text-danger octagram-remove" type="button" disabled={disabled} onClick={onRemove}>删除</button>
    </div>
  );
}

function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "文件大小未知";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let size = bytes;
  let unit = -1;
  do {
    size /= 1024;
    unit += 1;
  } while (size >= 1024 && unit < units.length - 1);
  return `${new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 1 }).format(size)} ${units[unit]}`;
}
