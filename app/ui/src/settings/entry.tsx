import type { Root } from "react-dom/client";
import { SettingsApp } from "./SettingsApp";
import { SettingsProvider } from "./store";
import "./style.scss";

export function renderSettings(root: Root) {
  root.render(<SettingsProvider><SettingsApp /></SettingsProvider>);
}
