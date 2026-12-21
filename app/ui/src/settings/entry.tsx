import { getCurrentWindow } from "@tauri-apps/api/window";
import { finishSettingsRequests, hasTauri } from "../ipc";
import type { Root } from "react-dom/client";
import { SettingsApp } from "./SettingsApp";
import { SettingsProvider } from "./store";
import "./style.scss";

export function renderSettings(root: Root) {
  if (hasTauri) {
    // Tauri destroys the last window when this handler resolves.
    void getCurrentWindow().onCloseRequested(async () => {
      document.body.inert = true;
      await finishSettingsRequests();
    });
  }
  root.render(<SettingsProvider><SettingsApp /></SettingsProvider>);
}
