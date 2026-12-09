import { createRoot } from "react-dom/client";
import "./style.scss";
import { CandidateApp } from "./candidate/CandidateApp";
import { CandidateMenu } from "./candidate/CandidateMenu";
import { SettingsApp } from "./settings/SettingsApp";
import { SettingsProvider } from "./settings/store";

const params = new URLSearchParams(window.location.search);
const isMenu = params.has("candidate-menu");
const isSettings = !isMenu && (params.has("settings") || params.has("guide"));

// Apply the candidate window's transparent document mode before its first
// paint so the measured candidate page appears on a transparent native window.
if (!isSettings) {
  document.documentElement.className = "candidate-document";
  document.body.className = "candidate-body";
}

createRoot(document.getElementById("app-root")!).render(
  isMenu
    ? <CandidateMenu />
    : isSettings
      ? <SettingsProvider><SettingsApp /></SettingsProvider>
      : <CandidateApp />,
);
