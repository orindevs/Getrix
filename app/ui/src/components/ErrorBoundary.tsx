/**
 * Last-resort UI error boundary: a render crash shows a friendly,
 * styled fallback instead of a white window. Raw error text is only
 * shown when Developer options are enabled (the store may itself be
 * the thing that crashed, so this reads the flag defensively).
 */
import { Component, type ReactNode } from "react";
import { useStore } from "../lib/store";

interface Props {
  children: ReactNode;
}
interface State {
  error: Error | null;
}

export class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: { componentStack?: string | null }) {
    console.error("Getrix UI crashed:", error, info.componentStack ?? "");
  }

  render() {
    if (this.state.error) {
      let detail = "";
      try {
        if (useStore.getState().developer) detail = this.state.error.message;
      } catch {
        /* store unavailable — stay friendly */
      }
      return (
        <main className="startup-error" aria-labelledby="ui-crash-title">
          <div className="card">
            <h1 id="ui-crash-title">Something went wrong</h1>
            <p className="msg" role="alert">
              The interface hit an unexpected error. Your downloads are unaffected;
              reload the window to continue.
            </p>
            {detail ? <p className="startup-guidance mono">{detail}</p> : null}
            <div className="actions">
              <button
                type="button"
                className="btn btn--primary"
                onClick={() => window.location.reload()}
              >
                Reload
              </button>
            </div>
          </div>
        </main>
      );
    }
    return this.props.children;
  }
}
