/**
 * Candidate palette catalogue: identity only. Colours live in
 * `styles/_candidate.scss` under `[data-candidate-theme="<id>"]`, so the
 * settings swatches and the real candidate window read the same variables.
 *
 * A palette is added in three places: this list, that stylesheet, and
 * `CANDIDATE_THEME_IDS` in `packages/ui/src-tauri/src/ui_preferences.rs`, which
 * validates the id when it is saved. Light palettes come first so the grid
 * keeps 青绿 in the first slot and groups the dark schemes together.
 */
export const CANDIDATE_THEMES = [
  { id: "green", name: "青绿", en: "Jade" },
  { id: "blue", name: "晴蓝", en: "Azure" },
  { id: "sage", name: "鼠尾草", en: "Sage" },
  { id: "indigo", name: "暮靛", en: "Dusk Indigo" },
  { id: "autumn", name: "秋茶", en: "Autumn Tea" },
  { id: "lilac", name: "雾紫", en: "Mist Lilac" },
  { id: "apricot", name: "暖杏", en: "Warm Apricot" },
  { id: "glacier", name: "冰川青", en: "Glacier" },
  { id: "coral", name: "珊瑚", en: "Soft Coral" },
  { id: "dark", name: "深色", en: "Midnight" },
  { id: "ocean", name: "深海", en: "Deep Ocean" },
  { id: "plum", name: "夜紫", en: "Night Plum" },
] as const;

export type CandidateThemeId = (typeof CANDIDATE_THEMES)[number]["id"];
