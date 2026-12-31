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
  const model = settings.octagram_model;
  const statusLabel = model === null ? "尚未导入" : model.enabled ? "已启用" : "已停用";

  const removeModel = async () => {
    if (!model) return;
    if (!window.confirm(`确定移除“${model.name}”吗？模型文件将从本机删除；运行中的引擎会自动重启以释放文件。`)) return;
    await update(
      { type: "remove_octagram_model" },
      "Octagram 模型已移除，设置已更新",
    );
  };

  const setEnabled = async (enabled: boolean) => {
    await update({ type: "octagram_model_enabled", enabled });
  };

  return (
    <div className="page-stack">
      <section className="panel lm-card" aria-label="YivacyIME-LM 神经重排设置">
        <div className="lm-card-row">
          <div className="lm-card-copy">
            <h2>YivacyIME-LM 神经重排</h2>
            <p className="lm-card-desc">
              结合拼音和上下文，在本机调整长句候选的顺序。
            </p>
          </div>
          <Toggle
            id="reranker-enabled-toggle"
            ariaLabel="启用 YivacyIME-LM 神经重排"
            checked={settings.reranker_enabled}
            disabled={busy}
            onChange={(enabled) => void update({ type: "engine", reranker_enabled: enabled })}
          />
        </div>
        <ContextSetting
          field="reranker_context_enabled"
          id="reranker-context-toggle"
          model="神经重排"
          description="结合同会话最近已上屏文字做端侧条件重排"
          checked={settings.reranker_context_enabled}
          disabled={busy || !settings.reranker_enabled}
        />
      </section>

      <section className="panel table-panel octagram-panel" aria-label="Octagram 搭配模型">
        <div className="lm-panel-header">
          <div className="lm-panel-heading">
            <h2>Octagram 搭配模型</h2>
            <div className="table-summary">{statusLabel}</div>
          </div>
          <FileImportSection
            label={model ? "更换模型" : "导入模型"}
            inputId="octagram-file-input"
            accept={accept}
            disabled={busy}
            onChoose={() => void chooseOctagram()}
            onPreviewFileSelected={handlePreviewOctagram}
          />
        </div>
        {model ? (
          <div className="octagram-list">
            <OctagramModelRow
              item={model}
              disabled={busy}
              onToggle={(enabled) => void setEnabled(enabled)}
              onRemove={() => void removeModel()}
            />
          </div>
        ) : null}
        <ContextSetting
          field="octagram_context_enabled"
          id="octagram-context-toggle"
          model="Octagram"
          description="保留同会话已上屏文字作搭配前文"
          checked={settings.octagram_context_enabled}
          disabled={busy}
        />
      </section>

      <section className="callout octagram-callout">
        <span className="callout-icon"><InfoOutlinedIcon fontSize="inherit" /></span>
        <div>
          <strong>双模型协同精排长句</strong>
          <p>Octagram 根据词语搭配找出候选，YivacyIME-LM 再按语义排序。两者都保留原词典内容。删除模型时，运行中的引擎会自动重启。</p>
        </div>
      </section>
    </div>
  );
}

function ContextSetting({ field, id, model, description, checked, disabled }: {
  field: "reranker_context_enabled" | "octagram_context_enabled";
  id: string;
  model: string;
  description: string;
  checked: boolean;
  disabled: boolean;
}) {
  const { update } = useSettings();
  const label = "会话内连续上屏上下文";
  return (
    <div className="lm-panel-footer">
      <div className="lm-card-copy">
        <strong>{label}</strong>
        <p className="lm-card-desc">{description}</p>
      </div>
      <Toggle
        id={id}
        ariaLabel={`${model} ${label}`}
        checked={checked}
        disabled={disabled}
        onChange={(enabled) => void update({ type: "engine", [field]: enabled })}
      />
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
      <Toggle ariaLabel={`${item.name} 启用 Octagram 模型`} checked={item.enabled} onChange={onToggle} disabled={disabled} className="compact-toggle" />
      <button className="text-danger octagram-remove" type="button" disabled={disabled} onClick={onRemove}>删除</button>
    </div>
  );
}

function formatFileSize(bytes: number): string {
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
