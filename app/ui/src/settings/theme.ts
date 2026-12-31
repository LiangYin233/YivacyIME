import type { SettingsTheme } from "../types";

export const SETTINGS_THEME_STORAGE_KEY = "yivacy-settings-theme";

export function isSettingsTheme(value: unknown): value is SettingsTheme {
  return value === "system" || value === "light" || value === "dark";
}

export function applySettingsTheme(theme: SettingsTheme): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  if (theme === "system") root.removeAttribute("data-theme");
  else root.dataset.theme = theme;
  try {
    window.localStorage.setItem(SETTINGS_THEME_STORAGE_KEY, theme);
  } catch {
    /* optional cache */
  }
}

export function resolveEffectiveColorMode(
  theme: SettingsTheme,
  systemMode: "light" | "dark",
): "light" | "dark" {
  return theme === "system" ? systemMode : theme;
}
