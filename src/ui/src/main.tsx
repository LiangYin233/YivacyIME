import { createRoot } from "react-dom/client";
import "./style.css";
import { CandidateApp } from "./candidate/CandidateApp";
import { SettingsApp } from "./settings/SettingsApp";
import { SettingsProvider } from "./settings/store";

const isSettings = window.location.hash === "#settings" || new URLSearchParams(window.location.search).has("settings");

createRoot(document.getElementById("app-root")!).render(
  isSettings
    ? <SettingsProvider><SettingsApp /></SettingsProvider>
    : <CandidateApp />,
);
