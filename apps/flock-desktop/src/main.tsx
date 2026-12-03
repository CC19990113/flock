import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import { PreferencesProvider } from "./PreferencesContext";
import { applyPreferencesToDocument, loadPreferences } from "./preferences";
import "./styles.css";

applyPreferencesToDocument(loadPreferences());

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <PreferencesProvider>
      <App />
    </PreferencesProvider>
  </React.StrictMode>
);
