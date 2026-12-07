import { Component, type ErrorInfo, type ReactNode } from "react";

type State = { error: Error | null };

/**
 * Last-resort boundary: one malformed deep link or render error should show a
 * reload prompt, not blank the whole console.
 */
export default class ErrorBoundary extends Component<
  { children: ReactNode },
  State
> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("portal render failed", error, info.componentStack);
  }

  render() {
    if (this.state.error) {
      return (
        <div className="blank">
          <strong>Something went wrong.</strong> Reload the page to continue.
          <pre>{this.state.error.message}</pre>
        </div>
      );
    }
    return this.props.children;
  }
}
