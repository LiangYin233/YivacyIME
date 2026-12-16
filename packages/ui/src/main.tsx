import { createRoot } from "react-dom/client";
import "./style.scss";
import { CandidateApp } from "./candidate/CandidateApp";
import { CandidateMenu } from "./candidate/CandidateMenu";

const params = new URLSearchParams(window.location.search);
const isMenu = params.has("candidate-menu");
const isSettings = !isMenu && (params.has("settings") || params.has("guide"));

// Apply the candidate window's transparent document mode before its first
// paint so the measured candidate page appears on a transparent native window.
if (!isSettings) {
  document.documentElement.className = "candidate-document";
  document.body.className = "candidate-body";
}

const root = createRoot(document.getElementById("app-root")!);
if (isSettings) {
  void import("./settings/entry").then(({ renderSettings }) => renderSettings(root));
} else {
  root.render(isMenu ? <CandidateMenu /> : <CandidateApp />);
}
