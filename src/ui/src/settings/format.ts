import type { SettingsSection } from "../types";

const TITLES: Record<SettingsSection, string> = {
  overview: "输入配置",
  appearance: "候选框外观",
  dictionaries: "词典管理",
  octagram: "搭配模型",
  user: "用户词典",
  system: "系统设置",
};

const DESCRIPTIONS: Partial<Record<SettingsSection, string>> = {
  system: "管理隐私选项与本机数据。",
};

export function sectionTitle(section: SettingsSection): string {
  return TITLES[section];
}

export function sectionDescription(section: SettingsSection): string | undefined {
  return DESCRIPTIONS[section];
}
