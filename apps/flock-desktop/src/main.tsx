import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import { PreferencesProvider } from "./PreferencesContext";
import { applyPreferencesToDocument, loadPreferences } from "./preferences";
import { initializeStyles, pauseStyles } from "./styleOverrides";
import "./styles.css";

applyPreferencesToDocument(loadPreferences());
initializeStyles();

// Works even if a valid rule hides the entire settings UI.
window.addEventListener("keydown", event => {
  if ((event.metaKey || event.ctrlKey) && event.shiftKey && event.code === "Comma") {
    event.preventDefault();
    pauseStyles();
  }
}, true);

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <PreferencesProvider>
      <App />
    </PreferencesProvider>
  </React.StrictMode>
);
