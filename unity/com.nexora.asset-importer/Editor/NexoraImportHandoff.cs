using System;
using System.IO;
using System.Security.Cryptography;
using UnityEngine;

namespace Nexora.AssetImporter
{
    /// <summary>
    /// One imported delivery, reported back to the Nexora desktop app through
    /// a file-based handoff folder. Field names mirror
    /// <c>jobs::UpdateUnityDeliveryStatusInput</c> (camelCase) so the future
    /// desktop-side poller can forward them to
    /// <c>update_unity_delivery_status</c> as-is:
    ///
    ///   deliveryId, status, errorMessage, importedAssetPath, prefabPath,
    ///   validationReport
    ///
    /// The extra fields (assetPath, checksum, unityVersion, importedAtMs)
    /// are import evidence for that poller. <c>checksum</c> is the lowercase
    /// hex SHA-256 of the delivered file — the same value the desktop app
    /// stores in <c>unity_deliveries.approved_artifact_checksum</c>, which
    /// is the key to match a handoff record to its delivery row until
    /// file-system deliveries carry a delivery id.
    /// </summary>
    [Serializable]
    public sealed class NexoraImportHandoffRecord
    {
        public string deliveryId = "";
        public string status = "delivered";
        public string errorMessage = "";
        public string importedAssetPath = "";
        public string prefabPath = "";
        public string validationReport = "";
        public string assetPath = "";
        public string checksum = "";
        public string unityVersion = "";
        public long importedAtMs;
    }

    /// <summary>
    /// The handoff folder lives at the Unity project root, OUTSIDE Assets
    /// (so Unity never imports the records and the watcher never sees its
    /// own output): &lt;unity-project&gt;/.nexora/unity-import/*.json. The
    /// desktop app knows the Unity project root (unity_project_targets) and
    /// can poll the same folder.
    /// </summary>
    internal static class NexoraImportHandoff
    {
        internal const string RelativeDir = ".nexora/unity-import";

        internal static string ProjectRoot
        {
            get { return Path.GetFullPath(Path.Combine(Application.dataPath, "..")); }
        }

        internal static string HandoffDir
        {
            get { return Path.Combine(ProjectRoot, RelativeDir); }
        }

        internal static string EnsureDir()
        {
            var dir = HandoffDir;
            Directory.CreateDirectory(dir);
            return dir;
        }

        /// <summary>
        /// Writes one record per import event. File names are timestamped and
        /// collision-safe; records are append-only evidence, never mutated.
        /// </summary>
        internal static string Write(NexoraImportHandoffRecord record)
        {
            var dir = EnsureDir();
            var stem = Sanitize(Path.GetFileNameWithoutExtension(record.assetPath));
            var name = string.Format(
                "{0:yyyyMMddTHHmmssfff}-{1}-{2}.json",
                DateTime.UtcNow,
                string.IsNullOrEmpty(stem) ? "asset" : stem,
                Guid.NewGuid().ToString("N").Substring(0, 8));
            var path = Path.Combine(dir, name);
            File.WriteAllText(path, JsonUtility.ToJson(record, true));
            return path;
        }

        /// <summary>Lowercase hex SHA-256, matching the desktop app's checksums.</summary>
        internal static string Sha256Hex(string absolutePath)
        {
            using (var sha = SHA256.Create())
            using (var stream = File.OpenRead(absolutePath))
            {
                var hash = sha.ComputeHash(stream);
                var hex = new char[hash.Length * 2];
                for (var i = 0; i < hash.Length; i++)
                {
                    hex[i * 2] = Nibble(hash[i] >> 4);
                    hex[i * 2 + 1] = Nibble(hash[i] & 0xF);
                }
                return new string(hex);
            }
        }

        private static char Nibble(int value)
        {
            return (char)(value < 10 ? '0' + value : 'a' + (value - 10));
        }

        private static string Sanitize(string stem)
        {
            if (string.IsNullOrEmpty(stem))
            {
                return "asset";
            }
            var chars = stem.ToCharArray();
            for (var i = 0; i < chars.Length; i++)
            {
                if (!char.IsLetterOrDigit(chars[i]) && chars[i] != '-' && chars[i] != '_')
                {
                    chars[i] = '_';
                }
            }
            return new string(chars);
        }
    }
}
