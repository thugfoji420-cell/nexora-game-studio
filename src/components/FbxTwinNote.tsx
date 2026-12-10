import type { UnityFbxTwinPresentation } from "../services/engineDelivery";

/**
 * The FBX twin line on a Unity deployment card.
 *
 * It renders exactly what the deployment reported — a finalised publication, an
 * unconfirmed journal, or a refusal with its code — and nothing at all when the
 * deployment carried no contract publication information. A refusal is a warning
 * inside a successful deployment card, never an error.
 */
export function FbxTwinNote({ note }: { note: UnityFbxTwinPresentation | null | undefined }) {
  if (!note) return null;
  const warning = note.tone === "warning";
  return (
    <p
      role={warning ? "status" : undefined}
      style={{ color: warning ? "#ffcc80" : "#9cb0c6", fontSize: 12, marginTop: 6 }}
    >
      {warning ? "⚠ " : ""}
      <strong>{note.title}</strong> — {note.detail}
    </p>
  );
}
