import type { SettingsSection } from "../types";

const TITLES: Record<SettingsSection, string> = {
  overview: "输入配置",
  appearance: "候选框外观",
  dictionaries: "词典管理",
  octagram: "搭配模型",
  user: "用户词典",
  system: "系统设置",
};

const DESCRIPTIONS: Record<SettingsSection, string> = {
  overview: "选择输入方案，调整快捷键与候选行为。",
  appearance: "调整候选窗口的配色与动画，保存后立即生效。",
  dictionaries: "管理已安装词库、来源与启用状态。",
  octagram: "导入 Octagram 搭配模型，并选择当前用于候选重排的模型。",
  user: "查看和维护仅保存在本机的学习数据。",
  system: "管理隐私选项与本机数据。",
};

export function sectionTitle(section: SettingsSection): string {
  return TITLES[section];
}

export function sectionDescription(section: SettingsSection): string {
  return DESCRIPTIONS[section];
}
