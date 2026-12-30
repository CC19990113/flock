import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import { PreferencesProvider } from "./PreferencesContext";
import { applyPreferencesToDocument, loadPreferences } from "./preferences";
import { initializeStyles, pauseStyles } from "./styleOverrides";
import "./styles.css";
import { sendFrontendReport } from "./api";
import { installReporting, reportFailure } from "./runtime/diagnostics";

const detach = installReporting(sendFrontendReport);
import.meta.hot?.dispose(detach);
applyPreferencesToDocument(loadPreferences());
initializeStyles();

// Works even if a valid rule hides the entire settings UI.
window.addEventListener("keydown", event => {
  if ((event.metaKey || event.ctrlKey) && event.shiftKey && event.code === "Comma") {
    event.preventDefault();
    pauseStyles();
  }
}, true);

ReactDOM.createRoot(document.getElementById("root")!, {
  onCaughtError: error => reportFailure("render", error),
  onUncaughtError: error => {
    reportFailure("render", error);
    console.error(error);
  },
  onRecoverableError: error => reportFailure("render", error),
}).render(
  <React.StrictMode>
    <PreferencesProvider>
      <App />
    </PreferencesProvider>
  </React.StrictMode>
);
