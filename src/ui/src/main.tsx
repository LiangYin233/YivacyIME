import { createRoot } from "react-dom/client";
import "./style.css";
import { CandidateApp } from "./candidate/CandidateApp";
import { SettingsApp } from "./settings/SettingsApp";
import { SettingsProvider } from "./settings/store";

const isSettings = window.location.hash === "#settings" || new URLSearchParams(window.location.search).has("settings");

// Apply the candidate window's transparent document mode before its first
// paint so the native window can be shown as soon as a snapshot is emitted.
if (!isSettings) {
  document.documentElement.className = "candidate-document";
  document.body.className = "candidate-body";
}

createRoot(document.getElementById("app-root")!).render(
  isSettings
    ? <SettingsProvider><SettingsApp /></SettingsProvider>
    : <CandidateApp />,
);
