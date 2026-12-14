import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { TrayMenuApp } from "./components/TrayMenuApp";
import { I18nProvider } from "./i18n";
import "./styles/theme.css";

const isTrayMenu = new URLSearchParams(window.location.search).get("tray_menu") === "1";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    {isTrayMenu ? (
      <TrayMenuApp />
    ) : (
      <I18nProvider>
        <App />
      </I18nProvider>
    )}
  </React.StrictMode>,
);
