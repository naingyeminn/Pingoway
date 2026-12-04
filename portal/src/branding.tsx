import { toggleTheme, useTheme } from "./theme";

const configuredTitle =
  window.__PINGOWAY_CONFIG__?.title?.trim() ||
  import.meta.env.VITE_TITLE?.trim() ||
  "Pingoway Portal";

export const PORTAL_TITLE = configuredTitle;

export function Brand({ section }: { section: string }) {
  return (
    <div className="brand">
      {PORTAL_TITLE} <span>{section}</span>
    </div>
  );
}

export function ThemeToggle() {
  const theme = useTheme();
  const next = theme === "light" ? "dark" : "light";
  return (
    <button
      type="button"
      className="link theme-toggle"
      onClick={toggleTheme}
      title={`Switch to ${next} mode`}
      aria-label={`Switch to ${next} mode`}
    >
      {next === "light" ? "Light mode" : "Dark mode"}
    </button>
  );
}
