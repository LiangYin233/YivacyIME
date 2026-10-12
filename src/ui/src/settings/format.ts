import type { SettingsSection } from "../types";

const TITLES: Record<SettingsSection, string> = {
  overview: "输入配置",
  dictionaries: "词典管理",
  user: "用户词典",
  system: "系统设置",
};

const DESCRIPTIONS: Record<SettingsSection, string> = {
  overview: "选择输入方案，调整快捷键与候选行为。",
  dictionaries: "管理已安装词库、来源与启用状态。",
  user: "查看和维护仅保存在本机的学习数据。",
  system: "管理隐私选项与本机数据。",
};

export function sectionTitle(section: SettingsSection): string {
  return TITLES[section];
}

export function sectionDescription(section: SettingsSection): string {
  return DESCRIPTIONS[section];
}
