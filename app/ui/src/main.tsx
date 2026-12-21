import "./lib/css";
import "./i18n";
import { BackendRequired } from "./components/BackendRequired";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import MobileApp from "./components/mobile/MobileApp";
import { detectMobileLayout } from "./lib/platform";
import { isTauriRuntime } from "./lib/transport";

// Mobile (Tauri Android / narrow touch viewport) gets the mobile layout;
// desktop keeps the existing UI exactly. A plain browser still needs the
// backend — except the mobile shell, which renders honest empty states so
// it can be previewed (VITE_GETRIX_UI=mobile / ?ui=mobile).
const mobile = detectMobileLayout();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    {mobile ? (
      <ErrorBoundary>
        <MobileApp />
      </ErrorBoundary>
    ) : isTauriRuntime() ? (
      <ErrorBoundary>
        <App />
      </ErrorBoundary>
    ) : (
      <BackendRequired />
    )}
  </StrictMode>,
);
