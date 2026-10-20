import FolderOpenOutlinedIcon from "@mui/icons-material/FolderOpenOutlined";
import { useState } from "react";
import { hasTauri, invokeSettings } from "../../ipc";
import { useSettings } from "../store";
import { KeyMappingsView } from "../components/KeyMappingsView";

export function SystemPage() {
  const { settings, update, resetApplicationData, showToast } = useSettings();
  const [resettingKeyMappings, setResettingKeyMappings] = useState(false);
  const [resettingApplicationData, setResettingApplicationData] = useState(false);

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
      <section className="panel">
        <div className="panel-heading"><div><h2>数据与隐私</h2></div></div>
        <p className="panel-note">引擎设置保存在本机，重启引擎后生效。</p>
        <div className="setting-list">
          <div className="setting-line">
            <span><strong>数据目录</strong><small>{settings.data_dir || "正在获取本机目录…"}</small></span>
            <button className="row-menu" title="打开数据目录" aria-label="打开数据目录" onClick={() => void openDataDirectory()}><FolderOpenOutlinedIcon fontSize="inherit" /></button>
          </div>
          <label className="setting-line">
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
