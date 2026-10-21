# Changelog

## [0.1.0] — prototype

- Auto-import of externally delivered assets (watcher + throttled
  `AssetDatabase.Refresh`).
- Import verification (`.meta`, main asset, SHA-256 checksum matching
  `unity_deliveries.approved_artifact_checksum`).
- File-based import handoff at `.nexora/unity-import/`, shaped for
  `update_unity_delivery_status`.
- Menu: force sweep, open handoff folder, diagnostics.
