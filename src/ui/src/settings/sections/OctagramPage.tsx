import { useEffect, useRef, useState, type ChangeEvent, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import AddOutlinedIcon from "@mui/icons-material/AddOutlined";
import HubOutlinedIcon from "@mui/icons-material/HubOutlined";
import InfoOutlinedIcon from "@mui/icons-material/InfoOutlined";
import type { OctagramModelItem } from "../../types";
import { hasTauri } from "../../ipc";
import { useSettings } from "../store";
import { Toggle } from "../components/Toggle";

export function OctagramPage() {
  const { settings, update, refresh, showToast } = useSettings();
  const [busyLabel, setBusyLabel] = useState<string | null>(null);
  const importButtonRef = useRef<HTMLButtonElement>(null);
  const importOverlayRef = useRef<HTMLDivElement>(null);
  const previewModels = settings.octagram_models ?? [];

  useEffect(() => {
    if (busyLabel) importOverlayRef.current?.focus();
  }, [busyLabel]);

  const withBusyState = async (label: string, action: () => Promise<void>) => {
    setBusyLabel(label);
    try {
      await action();
    } finally {
      setBusyLabel(null);
      window.setTimeout(() => importButtonRef.current?.focus(), 0);
    }
  };

  const applyImportedModel = async (fileName: string, path?: string, bytes = 0) => {
    await withBusyState("正在导入 Octagram 模型", async () => {
      await update(
        "settings_import_octagram_model",
        path ? { path } : {},
        (draft) => {
          draft.octagram_models = draft.octagram_models.map((model) => ({ ...model, enabled: false }));
          draft.octagram_models.push({
            id: `octagram-preview-${Date.now()}`,
            name: fileName.replace(/\.[^.]+$/, ""),
            bytes,
            sha256: "预览模式",
            enabled: true,
          });
        },
        "Octagram 模型已导入，请重启引擎后生效",
      );
    });
  };

  const chooseAndImport = async () => {
    try {
      const selected = await openFileDialog({
        title: "导入 Octagram 模型",
        multiple: false,
        filters: [{ name: "Octagram 模型", extensions: ["gram"] }],
      });
      if (typeof selected !== "string") return;
      const fileName = selected.split(/[\\/]/).pop() || "octagram.gram";
      await applyImportedModel(fileName, selected);
    } catch (error) {
      showToast(`无法导入 Octagram 模型：${String(error)}`, "error");
    }
  };

  const onPreviewFileSelected = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    if (!file.name.toLowerCase().endsWith(".gram")) {
      showToast("请选择 .gram Octagram 模型", "error");
      return;
    }
    if (!file.size) {
      showToast("模型文件为空", "error");
      return;
    }
    void applyImportedModel(file.name, undefined, file.size);
  };

  const setEnabled = async (item: OctagramModelItem, enabled: boolean) => {
    await withBusyState(enabled ? "正在启用 Octagram 模型" : "正在停用 Octagram 模型", async () => {
      await update(
        "settings_set_octagram_model_enabled",
        { id: item.id, enabled },
        (draft) => {
          draft.octagram_models = draft.octagram_models.map((model) => ({
            ...model,
            enabled: model.id === item.id && enabled,
          }));
        },
        enabled ? "Octagram 模型已启用，请重启引擎后生效" : "Octagram 模型已停用，请重启引擎后生效",
      );
    });
  };

  const removeModel = async (item: OctagramModelItem) => {
    if (!window.confirm(`确定移除“${item.name}”吗？模型文件将从本机删除；运行中的引擎会自动重启以释放文件。`)) return;
    await withBusyState("正在移除 Octagram 模型", async () => {
      await update(
        "settings_remove_octagram_model",
        { id: item.id },
        (draft) => { draft.octagram_models = draft.octagram_models.filter((model) => model.id !== item.id); },
        "Octagram 模型已移除，设置已更新",
      );
      await refresh();
    });
  };

  const handleOverlayKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    event.preventDefault();
    event.stopPropagation();
  };

  return (
    <>
      <div className="page-stack" aria-busy={busyLabel !== null} inert={busyLabel !== null}>
        <section className="section-band compact-band">
          <div className="section-copy">
            <h2>Octagram 搭配模型</h2>
            <p>导入词语搭配模型，让输入法参考词语之间的关系调整词组候选顺序。导入后会自动启用。</p>
          </div>
          {hasTauri ? (
            <button ref={importButtonRef} className="primary-button file-picker-button" type="button" disabled={busyLabel !== null} onClick={() => void chooseAndImport()}>
              <span><AddOutlinedIcon fontSize="inherit" /></span> 导入模型
            </button>
          ) : (
            <label className="primary-button file-picker-button" htmlFor="octagram-file-input"><span><AddOutlinedIcon fontSize="inherit" /></span> 导入模型</label>
          )}
          {!hasTauri ? <input id="octagram-file-input" className="file-picker-input" type="file" accept=".gram" onChange={onPreviewFileSelected} /> : null}
        </section>

        <section className="panel table-panel octagram-panel" aria-label="已安装 Octagram 模型">
          <div className="table-toolbar">
            <div className="table-summary"><strong>{previewModels.length}</strong> 个模型 <span>·</span> {previewModels.filter((item) => item.enabled).length} 个已启用</div>
          </div>
          {previewModels.length ? (
            <div className="octagram-list">
              {previewModels.map((item) => (
                <OctagramModelRow
                  key={item.id}
                  item={item}
                  disabled={busyLabel !== null}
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
        </section>

        <section className="callout octagram-callout">
          <span className="callout-icon"><InfoOutlinedIcon fontSize="inherit" /></span>
          <div><strong>Octagram 会帮你调整词组候选顺序</strong><p>输入一串拼音时，它会参考前面词语和候选词之间的搭配，把更连贯的组合排在前面。它只调整候选顺序，不会修改词典内容。切换模型后重启引擎使设置生效；删除模型时引擎会自动重启。</p></div>
        </section>
      </div>

      {busyLabel ? (
        <div
          ref={importOverlayRef}
          className="dictionary-import-overlay"
          role="dialog"
          aria-modal="true"
          aria-labelledby="octagram-operation-title"
          tabIndex={-1}
          onKeyDown={handleOverlayKeyDown}
        >
          <div className="dictionary-import-card">
            <span className="dictionary-import-spinner" aria-hidden="true" />
            <strong id="octagram-operation-title">{busyLabel}</strong>
            <p>正在更新模型，请稍候。</p>
          </div>
        </div>
      ) : null}
    </>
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
  const shortHash = item.sha256.length > 16 ? `${item.sha256.slice(0, 12)}…` : item.sha256;

  return (
    <div className={`octagram-row ${item.enabled ? "octagram-row-enabled" : ""}`}>
      <div className="octagram-symbol"><HubOutlinedIcon fontSize="inherit" /></div>
      <div className="octagram-main">
        <strong>{item.name}</strong>
        <span>{formatFileSize(item.bytes)} · SHA-256 <code title={item.sha256}>{shortHash}</code></span>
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
