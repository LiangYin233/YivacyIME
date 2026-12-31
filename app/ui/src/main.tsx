import { createRoot } from "react-dom/client";
import "./style.scss";
import { CandidateApp } from "./candidate/CandidateApp";
import { CandidateMenu } from "./candidate/CandidateMenu";

const params = new URLSearchParams(window.location.search);
const isMenu = params.has("candidate-menu");
const isSettings = !isMenu && (params.has("settings") || params.has("guide"));

// Apply the candidate or settings document mode before first paint so neither
// window flashes an unstyled background during module loading.
if (isSettings) {
  document.documentElement.className = "settings-document";
  document.body.className = "settings-body";
  try {
    const cached = window.localStorage.getItem("yivacy-settings-theme");
    if (cached === "light" || cached === "dark") document.documentElement.dataset.theme = cached;
  } catch {
    /* optional cache */
  }
} else {
  document.documentElement.className = "candidate-document";
  document.body.className = "candidate-body";
}

const root = createRoot(document.getElementById("app-root")!);
if (isSettings) {
  void import("./settings/entry").then(({ renderSettings }) => renderSettings(root));
} else {
  root.render(isMenu ? <CandidateMenu /> : <CandidateApp />);
}
