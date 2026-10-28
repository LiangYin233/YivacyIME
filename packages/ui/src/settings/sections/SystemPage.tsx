import FolderOpenOutlinedIcon from "@mui/icons-material/FolderOpenOutlined";
import HistoryOutlinedIcon from "@mui/icons-material/HistoryOutlined";
import MemoryOutlinedIcon from "@mui/icons-material/MemoryOutlined";
import MenuBookOutlinedIcon from "@mui/icons-material/MenuBookOutlined";
import { useState } from "react";
import { hasTauri, invokeSettings } from "../../ipc";
import { useSettings } from "../store";
import { KeyMappingsView } from "../components/KeyMappingsView";
import { Toggle } from "../components/Toggle";

export function SystemPage() {
  const { settings, engineStatus, update, resetApplicationData, showToast } = useSettings();
  const [resettingKeyMappings, setResettingKeyMappings] = useState(false);
  const [resettingApplicationData, setResettingApplicationData] = useState(false);
  const [savingExtensions, setSavingExtensions] = useState(false);

  const saveExtensions = async (
    extensions: typeof settings.extensions,
    message: string,
  ) => {
    setSavingExtensions(true);
    try {
      await update("settings_set_extensions", { extensions }, (draft) => {
        draft.extensions = extensions;
      }, message);
    } finally {
      setSavingExtensions(false);
    }
  };

  const openDataDirectory = async () => {
    if (!hasTauri) {
      showToast("请在桌面应用中打开数据目录", "error");
      return;
    }
    const openedPath = await invokeSettings<string>(
      "settings_open_data_directory",
      undefined,
      (message) => showToast(message, "error"),
    );
    if (openedPath) showToast("已打开数据目录");
  };

  const resetKeyMappings = async () => {
    if (!hasTauri) {
      showToast("请在桌面应用中恢复默认键位", "error");
      return;
    }
    setResettingKeyMappings(true);
    try {
      await update(
        "settings_reset_key_mappings",
        {},
        () => {},
        "默认键位已恢复，重启引擎后生效",
      );
    } finally {
      setResettingKeyMappings(false);
    }
  };

  return (
    <div className="page-stack">
      <section className="panel system-preferences-panel">
        <div className="setting-list">
          <div className="setting-line">
            <span><strong>数据目录</strong><small>{settings.data_dir || "正在获取本机目录…"}</small></span>
            <button className="row-menu" title="打开数据目录" aria-label="打开数据目录" onClick={() => void openDataDirectory()}><FolderOpenOutlinedIcon fontSize="inherit" /></button>
          </div>
          <label className="setting-line log-level-setting">
            <span><strong>日志级别</strong></span>
            <select id="log-level" value={settings.log_level} onChange={(event) => {
              const level = event.target.value;
              void update("settings_set_log_level", { level }, (draft) => { draft.log_level = level; }, "日志级别已保存，重启引擎后生效");
            }}>
              <option value="error">仅错误</option>
              <option value="warn">警告</option>
              <option value="info">信息</option>
              <option value="debug">调试</option>
            </select>
          </label>
          <div className="setting-line">
            <span><strong>表情联想</strong><small>完整词条匹配时显示 Emoji 候选；重启引擎后生效</small></span>
            <Toggle
              id="emoji-enabled"
              ariaLabel="表情联想"
              checked={settings.extensions.emoji_enabled}
              disabled={savingExtensions}
              onChange={(enabled) => {
                const extensions = { ...settings.extensions, emoji_enabled: enabled };
                void saveExtensions(extensions, "表情联想设置已保存，重启引擎后生效");
              }}
            />
          </div>
          <label className="setting-line log-level-setting" htmlFor="opencc-profile">
            <span><strong>输出字形</strong><small>候选显示与上屏使用所选字形；重启引擎后生效</small></span>
            <select
              id="opencc-profile"
              value={settings.extensions.opencc_profile}
              disabled={savingExtensions}
              onChange={(event) => {
                const extensions = { ...settings.extensions, opencc_profile: event.currentTarget.value as typeof settings.extensions.opencc_profile };
                void saveExtensions(extensions, "输出字形设置已保存，重启引擎后生效");
              }}
            >
              <option value="unchanged">保持原文</option>
              <option value="s2t">繁体</option>
              <option value="t2s">简体</option>
            </select>
          </label>
        </div>
      </section>
      <section className="panel status-panel">
        <div className="panel-heading"><div><h2>引擎运行状态</h2></div></div>
        <div className="status-grid">
          <div className="status-item"><span className="status-icon blue"><MemoryOutlinedIcon fontSize="inherit" /></span><div><span>引擎版本</span><strong>{engineStatus?.engine_version ?? "—"}</strong></div></div>
          <div className="status-item"><span className="status-icon blue"><MenuBookOutlinedIcon fontSize="inherit" /></span><div><span>已加载词条</span><strong>{engineStatus?.dictionary_size.toLocaleString() ?? "—"}</strong></div></div>
          <div className="status-item"><span className="status-icon blue"><HistoryOutlinedIcon fontSize="inherit" /></span><div><span>APP 版本</span><strong>{__APP_VERSION__}</strong></div></div>
        </div>
      </section>
      <section className="panel">
        <div className="panel-heading">
          <div><h2>按键映射</h2></div>
          <button
            className="text-button"
            disabled={resettingKeyMappings}
            onClick={() => void resetKeyMappings()}
          >
            {resettingKeyMappings ? "正在恢复…" : "恢复默认映射"}
          </button>
        </div>
        <KeyMappingsView serializedMappings={settings.key_mapping_json} />
      </section>
      <section className="danger-zone">
        <div><h2>重置应用数据</h2></div>
        <button
          className="danger-button"
          disabled={resettingApplicationData}
          onClick={async () => {
            setResettingApplicationData(true);
            try {
              await resetApplicationData();
            } finally {
              setResettingApplicationData(false);
            }
          }}
        >
          {resettingApplicationData ? "正在重置…" : "重置全部数据"}
        </button>
      </section>
    </div>
  );
}
