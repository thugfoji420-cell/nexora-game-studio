using System.IO;
using UnityEditor;
using UnityEngine;

namespace Nexora.AssetImporter
{
    /// <summary>
    /// Manual entry points for the delivery watcher: force an import sweep,
    /// open the handoff folder, and show where everything lives.
    /// </summary>
    internal static class NexoraMenu
    {
        private const string Root = "Nexora/Asset Importer/";

        [MenuItem(Root + "Import Deliveries Now")]
        private static void ImportNow()
        {
            NexoraDeliveryWatcher.SweepNow();
            Debug.Log("[Nexora] Import sweep complete; results in " + NexoraImportHandoff.RelativeDir);
        }

        [MenuItem(Root + "Open Handoff Folder")]
        private static void OpenHandoffFolder()
        {
            var dir = NexoraImportHandoff.EnsureDir();
            EditorUtility.RevealInFinder(dir);
        }

        [MenuItem(Root + "About")]
        private static void About()
        {
            Debug.Log(string.Format(
                "[Nexora] Asset Importer 0.1.0\n  project root: {0}\n  handoff folder: {1}\n  watcher: automatic (external writes under Assets are imported and reported)",
                NexoraImportHandoff.ProjectRoot,
                NexoraImportHandoff.HandoffDir));
        }
    }
}
