import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { PORTAL_TITLE } from "./branding";
import { ConfirmProvider } from "./ConfirmDialog";
import ErrorBoundary from "./ErrorBoundary";
import "./styles.css";

const section = window.location.pathname.startsWith("/admin")
  ? "Admin"
  : window.location.pathname.startsWith("/developer")
    ? "Developer"
    : "Publisher";
document.title = `${PORTAL_TITLE} ${section}`;

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ConfirmProvider>
      <ErrorBoundary>
        <App />
      </ErrorBoundary>
    </ConfirmProvider>
  </StrictMode>,
);
