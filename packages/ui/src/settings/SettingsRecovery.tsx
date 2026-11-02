import { useState } from "react";
import { invokeSettings } from "../ipc";

export type ConfigIssue = { file: "runtime" | "engine" | "ui"; name: string; kind: string; location: string };

export function SettingsRecovery({ message, issues, retry }: { message: string; issues: ConfigIssue[]; retry: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const restore = async (issue: ConfigIssue) => {
    if (!window.confirm(`将备份 ${issue.name}，并恢复该文件的默认设置。继续吗？`)) return;
    setBusy(true);
    try {
      const result = await invokeSettings<{ backup_path: string | null; engine_applied: boolean }>("settings_restore_config", { file: issue.file }, setNotice);
      if (result) {
        setNotice(`已恢复 ${issue.name}${result.backup_path ? `，备份：${result.backup_path}` : ""}${result.engine_applied || issue.file === "ui" ? "" : "。修复完成后可在设置中重启引擎"}`);
        await retry();
      }
    } finally { setBusy(false); }
  };
  const reset = async () => {
    if (!window.confirm("将清空全部应用数据，包括用户词条、导入词典和模型，并重新安装默认词典。此操作无法撤销。继续吗？")) return;
    setBusy(true);
    try {
      const result = await invokeSettings<boolean>("settings_reset_application_data", undefined, setNotice);
      if (result) await retry();
    } finally { setBusy(false); }
  };
  return <main className="settings-recovery">
    <h1>恢复设置</h1>
    <p role="alert">{message}</p>
    <p>可以修复单个配置文件。原文件会先备份，用户词条、导入词典和模型会保留。</p>
    {issues.map((issue) => <article key={issue.file}>
      <h2>{issue.name}</h2>
      <p>{issue.kind === "Parse" ? "JSON 格式或字段类型错误" : issue.kind === "Io" ? "文件读取失败" : "配置字段校验失败"} · {issue.location}</p>
      <button disabled={busy} onClick={() => void restore(issue)}>备份并恢复此文件</button>
    </article>)}
    <div className="recovery-actions">
      <button disabled={busy} onClick={() => void retry()}>重新读取</button>
      <button disabled={busy} onClick={() => void invokeSettings("settings_open_data_directory", undefined, setNotice)}>打开数据目录</button>
      <button disabled={busy} onClick={() => void reset()}>重新初始化全部应用数据</button>
    </div>
    {notice && <p role="status">{notice}</p>}
  </main>;
}
