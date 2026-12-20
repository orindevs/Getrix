import "./lib/css";
import "./i18n";
import { BackendRequired } from "./components/BackendRequired";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { isTauriRuntime } from "./lib/transport";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    {isTauriRuntime() ? (
      <ErrorBoundary>
        <App />
      </ErrorBoundary>
    ) : (
      <BackendRequired />
    )}
  </StrictMode>,
);
