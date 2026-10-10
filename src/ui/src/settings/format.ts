import type { SettingsSection } from "../types";

export function statusLabel(value: string): string {
  return ({ running: "运行中", registered: "已注册", stopped: "已停止", unavailable: "不可用" } as Record<string, string>)[value] ?? value;
}

const TITLES: Record<SettingsSection, string> = {
  overview: "输入配置",
  dictionaries: "词典管理",
  user: "用户词典",
  system: "数据与诊断",
};

const DESCRIPTIONS: Record<SettingsSection, string> = {
  overview: "选择输入方案，调整快捷键与候选行为。",
  dictionaries: "管理已安装词库、来源与启用状态。",
  user: "查看和维护仅保存在本机的学习数据。",
  system: "检查运行状态、隐私选项与故障诊断。",
};

export function sectionTitle(section: SettingsSection): string {
  return TITLES[section];
}

export function sectionDescription(section: SettingsSection): string {
  return DESCRIPTIONS[section];
}
