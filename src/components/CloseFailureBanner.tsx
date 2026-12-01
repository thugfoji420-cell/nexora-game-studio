import type { CloseFailure } from "../pages/projectClose";
import { closeFailureText } from "../pages/projectClose";

/**
 * Persistent, actionable close-failure state.
 *
 * Rendered by App above every workspace, so navigating away cannot hide it. It
 * never says the project was closed: it says the close failed, quotes the
 * backend reason, states what is still true (the lock is held, nothing was
 * forced or retried), and offers the two honest next steps — recover the
 * project through the existing diagnosis panel, or dismiss the notice with the
 * project staying closed for this session.
 */
export function CloseFailureBanner({
  failure,
  onRecover,
  onDismiss,
}: {
  failure: CloseFailure;
  onRecover: () => void;
  onDismiss: () => void;
}) {
  return (
    <div className="error-banner close-failure" role="alert">
      <strong>{closeFailureText(failure)}</strong>
      <p className="muted" style={{ marginTop: 6 }}>
        The project is closed in this session, but its lock is still held. Nothing was released,
        forced, or retried. Recover the project to take the lock over deliberately.
      </p>
      <code style={{ display: "block", marginTop: 6, fontSize: 12 }}>{failure.root}</code>
      <div style={{ display: "flex", gap: 8, marginTop: 10, flexWrap: "wrap" }}>
        <button className="btn btn--secondary btn--sm" type="button" onClick={onRecover}>
          Recover project…
        </button>
        <button className="btn btn--ghost btn--sm" type="button" onClick={onDismiss}>
          Dismiss
        </button>
      </div>
    </div>
  );
}
