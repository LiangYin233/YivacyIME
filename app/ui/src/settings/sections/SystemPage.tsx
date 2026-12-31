import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import DeleteSweepOutlinedIcon from "@mui/icons-material/DeleteSweepOutlined";
import FolderOpenOutlinedIcon from "@mui/icons-material/FolderOpenOutlined";
import HistoryOutlinedIcon from "@mui/icons-material/HistoryOutlined";
import MenuBookOutlinedIcon from "@mui/icons-material/MenuBookOutlined";
import VerifiedUserOutlinedIcon from "@mui/icons-material/VerifiedUserOutlined";
import WifiOffOutlinedIcon from "@mui/icons-material/WifiOffOutlined";
import { hasTauri, invokeSettings } from "../../ipc";
import { useSettings } from "../store";
import { isSettingsTheme } from "../theme";
import { SettingsSelect } from "../components/SettingsSelect";

const PRIVACY_GUARANTEES = [
  {
    Icon: WifiOffOutlinedIcon,
    title: "零联网通信",
    detail: "不包含联网或遥测模块，仅通过本机命名管道与本地引擎通信。",
  },
  {
    Icon: DeleteSweepOutlinedIcon,
    title: "学习与数据完全可控",
    detail: "仅记录本地词频与自造词，可随时关闭学习或导出、清空用户词典。",
  },
] as const;

export function SystemPage() {
  const { settings, engineStatus, update, showToast, setActiveSection } = useSettings();
  const openDataDirectory = async () => {
    if (!hasTauri) {
      showToast("请在桌面应用中打开数据目录", "error");
      return;
    }
    const openedPath = await invokeSettings(
      "settings_open_data_directory",
      undefined,
      (message) => showToast(message, "error"),
    );
    if (openedPath) showToast("已打开数据目录");
  };

  return (
    <div className="page-stack">
      <section className="panel system-preferences-panel">
        <h2>常规</h2>
        <div className="setting-list">
          <div className="setting-line">
            <span className="data-directory"><strong>数据目录</strong><small>{settings.data_dir || "正在获取本机目录…"}</small></span>
            <button className="row-menu" title="打开数据目录" aria-label="打开数据目录" onClick={() => void openDataDirectory()}><FolderOpenOutlinedIcon fontSize="inherit" /></button>
          </div>
          <label className="setting-line" htmlFor="settings-theme">
            <span><strong>外观主题</strong><small>切换设置窗口的浅色或深色界面</small></span>
            <SettingsSelect
              id="settings-theme"
              width="compact"
              value={settings.settings_theme}
              onChange={(event) => {
                const value = event.currentTarget.value;
                if (isSettingsTheme(value)) {
                  void update({ type: "ui", settings_theme: value });
                }
              }}
            >
              <option value="system">跟随系统</option>
              <option value="light">浅色</option>
              <option value="dark">深色</option>
            </SettingsSelect>
          </label>
          <label className="setting-line log-level-setting">
            <span><strong>日志级别</strong></span>
            <SettingsSelect id="log-level" width="compact" value={settings.log_level} onChange={(event) => {
              const level = event.target.value;
              void update({ type: "runtime", log_level: level });
            }}>
              <option value="error">仅错误</option>
              <option value="warn">警告</option>
              <option value="info">信息</option>
              <option value="debug">调试</option>
            </SettingsSelect>
          </label>
        </div>
      </section>
      <section className="panel status-panel">
        <div className="panel-heading"><h2>版本与运行状态</h2>
          <span className="panel-meta">{engineStatus === undefined ? "检查中" : engineStatus ? "引擎运行中" : "引擎未连接"}</span>
        </div>
        <div className="status-grid">
          <div className="status-item"><span className="status-icon blue"><HistoryOutlinedIcon fontSize="inherit" /></span><div><span>版本</span><strong>{engineStatus?.engine_version || __APP_VERSION__}</strong></div></div>
          <div className="status-item"><span className="status-icon blue"><MenuBookOutlinedIcon fontSize="inherit" /></span><div><span>已加载词条</span><strong>{engineStatus?.dictionary_size.toLocaleString() ?? "—"}</strong></div></div>
        </div>
      </section>
      <section className="panel privacy-panel" aria-labelledby="privacy-heading">
        <div className="privacy-heading">
          <div className="privacy-heading-title">
            <span className="privacy-heading-icon" aria-hidden="true"><VerifiedUserOutlinedIcon fontSize="inherit" /></span>
            <strong id="privacy-heading">隐私边界</strong>
          </div>
          <span>完全离线</span>
        </div>
        <p className="privacy-copy">所有输入解码与词频学习均在你的电脑本地完成，绝不上传任何键入内容。</p>
        <ul className="privacy-list">
          {PRIVACY_GUARANTEES.map(({ Icon, title, detail }) => (
            <li className="privacy-item" key={title}>
              <span className="privacy-item-icon" aria-hidden="true"><Icon fontSize="inherit" /></span>
              <div className="privacy-item-copy">
                <strong>{title}</strong>
                <span>{detail}</span>
              </div>
            </li>
          ))}
        </ul>
        <div className="privacy-actions">
          <button className="text-button" onClick={() => setActiveSection("user")}>
            管理用户词典 <ArrowForwardOutlinedIcon fontSize="inherit" />
          </button>
        </div>
      </section>
    </div>
  );
}
