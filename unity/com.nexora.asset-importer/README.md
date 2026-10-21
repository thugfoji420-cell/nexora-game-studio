# Nexora Asset Importer (com.nexora.asset-importer)

UPM package that seams the Nexora desktop app's **file-system asset
delivery** into the Unity Editor. Delivered assets appear in `Assets/`
already — this package makes the import *seamless*:

1. **Detect** — a `FileSystemWatcher` notices files written into the
   project's `Assets` tree by an external process (the Nexora delivery
   copy), without you switching focus to Unity.
2. **Import** — a throttled main-thread tick calls
   `AssetDatabase.Refresh()`, so deliveries are imported within ~1 second.
3. **Verify** — each delivered file is checked (`.meta` written, main asset
   produced) and checksummed (lowercase hex SHA-256, matching the desktop
   app's `unity_deliveries.approved_artifact_checksum`).
4. **Report** — one JSON record per import lands in
   `<unity-project>/.nexora/unity-import/`, shaped for the desktop app's
   `update_unity_delivery_status` input so the `unity_deliveries` lifecycle
   (`ready_for_import → importing → delivered`) can close automatically.

Unity 2021.3 or newer. Editor-only; nothing ships in player builds.

## Install

Any one of:

- **From disk** — Package Manager → *+* → *Add package from disk…* →
  select this folder's `package.json`.
- **From git** — Package Manager → *+* → *Add package from git URL…* →
  `<repo-url>?path=unity/com.nexora.asset-importer`.
- **Embedded** — copy this folder into your Unity project's `Packages/`
  directory.

No configuration: the watcher activates on load and logs
`[Nexora] Delivery watcher active on the Assets tree.`

## Menu

`Nexora → Asset Importer →`

- **Import Deliveries Now** — force a sweep (same as waiting ~1s).
- **Open Handoff Folder** — reveal `.nexora/unity-import/`.
- **About** — log the project root and handoff paths.

## Handoff contract

One `*.json` per imported file (append-only, timestamped names):

| Record field | Maps to `UpdateUnityDeliveryStatusInput` | Notes |
|---|---|---|
| `deliveryId` | `deliveryId` | Empty today — file-system deliveries carry no id (see limitations) |
| `status` | `status` | `delivered`, `needs_review`, or `failed` |
| `errorMessage` | `errorMessage` | Verification failure detail |
| `importedAssetPath` | `importedAssetPath` | Project-relative, forward slashes |
| `prefabPath` | `prefabPath` | Set when the delivered file is a prefab |
| `validationReport` | `validationReport` | `meta=…; mainAsset=…; bytes=…; sha256=…` |
| `assetPath`, `checksum`, `unityVersion`, `importedAtMs` | — | Import evidence; `checksum` matches `unity_deliveries.approved_artifact_checksum` |

Until deliveries carry their delivery id, the desktop-side poller matches a
record to its `unity_deliveries` row by **checksum** (and asset path).

## Prototype limitations

- **No desktop-side write-back yet.** The handoff folder is the seam; the
  Nexora app does not poll it yet, so `unity_deliveries.status` still
  advances manually via the app UI. The record shape is ready for a poller
  to forward verbatim.
- **`deliveryId` is empty.** The file-system delivery writes assets,
  `.meta` files and prefabs, but no delivery id; matching is by checksum
  until the delivery gains a manifest.
- **Everything external is reported.** Any file written into `Assets` from
  outside Unity (including Nexora chat-agent script writes) is imported and
  reported, not only pipeline deliveries. Filtering to the delivery
  conventions (`Assets/Nexora`, `Assets/Models`, `Assets/Art`,
  `Assets/Game`) is a follow-up tightening.
- **Verified in-editor only.** This prototype is authored without a Unity
  installation in CI; compile and run it in the Editor before relying on
  it.
