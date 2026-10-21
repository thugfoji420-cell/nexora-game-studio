using System;
using System.Collections.Concurrent;
using System.IO;
using UnityEditor;
using UnityEngine;

namespace Nexora.AssetImporter
{
    /// <summary>
    /// Seams the file-system delivery into Unity: watches the project's
    /// Assets tree for files written by an EXTERNAL process (the Nexora
    /// desktop app's atomic delivery copy), imports them without a focus
    /// switch, verifies the import, and reports each result to the
    /// &lt;unity-project&gt;/.nexora/unity-import handoff folder.
    ///
    /// Threading contract: FileSystemWatcher raises its events on threadpool
    /// threads where no Unity API may be called. Events only enqueue paths
    /// and raise a flag; all Unity work happens later on the main thread
    /// inside the EditorApplication.update tick.
    ///
    /// Deliberately scope-free on purpose: any externally written asset is
    /// imported and reported (which also covers scripts written by the
    /// Nexora chat agent). Tightening the handoff to the delivery
    /// conventions (Assets/Nexora, Assets/Models, Assets/Art, Assets/Game)
    /// is a candidate follow-up, not a prototype constraint.
    /// </summary>
    [InitializeOnLoad]
    internal static class NexoraDeliveryWatcher
    {
        private static readonly ConcurrentQueue<string> Pending = new ConcurrentQueue<string>();
        private static readonly object Gate = new object();
        private static FileSystemWatcher _watcher;
        private static bool _dirty;
        private static double _nextSweep;

        static NexoraDeliveryWatcher()
        {
            Start();
            EditorApplication.update += Tick;
        }

        internal static void Start()
        {
            lock (Gate)
            {
                if (_watcher != null)
                {
                    _watcher.Dispose();
                    _watcher = null;
                }

                var assets = Path.Combine(NexoraImportHandoff.ProjectRoot, "Assets");
                if (!Directory.Exists(assets))
                {
                    Debug.LogWarning("[Nexora] Assets folder not found; delivery watcher is idle.");
                    return;
                }

                _watcher = new FileSystemWatcher(assets)
                {
                    IncludeSubdirectories = true,
                    NotifyFilter = NotifyFilters.FileName | NotifyFilters.LastWrite | NotifyFilters.Size,
                    Filter = "*.*",
                };
                _watcher.Created += OnChanged;
                _watcher.Changed += OnChanged;
                _watcher.Renamed += OnRenamed;
                _watcher.EnableRaisingEvents = true;
            }
            Debug.Log("[Nexora] Delivery watcher active on the Assets tree.");
        }

        /// <summary>Menu entry point: force an immediate import sweep.</summary>
        internal static void SweepNow()
        {
            _nextSweep = 0;
            _dirty = true;
            Tick();
        }

        private static void OnChanged(object sender, FileSystemEventArgs args)
        {
            Enqueue(args.FullPath);
        }

        private static void OnRenamed(object sender, RenamedEventArgs args)
        {
            // Only the new name is a delivered file; the old one is gone.
            Enqueue(args.FullPath);
        }

        private static void Enqueue(string fullPath)
        {
            if (IsMeta(fullPath))
            {
                // Unity's own .meta writes must not re-trigger imports, or
                // the watcher would chase its own tail.
                return;
            }
            Pending.Enqueue(fullPath);
            _dirty = true;
        }

        private static bool IsMeta(string path)
        {
            return path != null && path.EndsWith(".meta", StringComparison.OrdinalIgnoreCase);
        }

        private static void Tick()
        {
            if (!_dirty || EditorApplication.isPlayingOrWillChangePlaymode)
            {
                return;
            }
            if (EditorApplication.timeSinceStartup < _nextSweep)
            {
                return;
            }
            // Debounce: bursts of writes (a delivery copies several files)
            // collapse into one refresh, one second after the first event.
            _dirty = false;
            _nextSweep = EditorApplication.timeSinceStartup + 1.0;

            AssetDatabase.Refresh(ImportAssetOptions.Default);

            string fullPath;
            while (Pending.TryDequeue(out fullPath))
            {
                VerifyAndReport(fullPath);
            }
        }

        private static void VerifyAndReport(string fullPath)
        {
            var assetPath = ToProjectRelative(fullPath);
            if (string.IsNullOrEmpty(assetPath) || IsMeta(assetPath))
            {
                return;
            }

            var record = new NexoraImportHandoffRecord
            {
                assetPath = assetPath,
                importedAssetPath = assetPath,
                unityVersion = Application.unityVersion,
                importedAtMs = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(),
                prefabPath = assetPath.EndsWith(".prefab", StringComparison.OrdinalIgnoreCase)
                    ? assetPath
                    : "",
            };

            try
            {
                if (!File.Exists(fullPath))
                {
                    // Renamed away or deleted between event and import.
                    record.status = "failed";
                    record.errorMessage = "delivered file disappeared before import";
                }
                else
                {
                    record.checksum = NexoraImportHandoff.Sha256Hex(fullPath);
                    var hasMeta = File.Exists(fullPath + ".meta");
                    var mainAsset = AssetDatabase.LoadMainAssetAtPath(assetPath);
                    var mainType = mainAsset == null ? "none" : mainAsset.GetType().Name;

                    if (!hasMeta)
                    {
                        record.status = "needs_review";
                        record.errorMessage = "Unity wrote no .meta for the delivered file";
                    }
                    else if (mainAsset == null)
                    {
                        record.status = "needs_review";
                        record.errorMessage = "Unity produced no main asset for the delivered file";
                    }
                    else
                    {
                        record.status = "delivered";
                    }
                    record.validationReport = string.Format(
                        "meta={0}; mainAsset={1}; bytes={2}; sha256={3}",
                        hasMeta ? "present" : "missing",
                        mainType,
                        new FileInfo(fullPath).Length,
                        record.checksum);
                }
            }
            catch (Exception error)
            {
                record.status = "failed";
                record.errorMessage = error.Message;
            }

            var handoffPath = NexoraImportHandoff.Write(record);
            Debug.Log(string.Format(
                "[Nexora] {0}: {1} (handoff: {2})",
                record.status,
                assetPath,
                handoffPath));
        }

        private static string ToProjectRelative(string fullPath)
        {
            var root = NexoraImportHandoff.ProjectRoot;
            var full = Path.GetFullPath(fullPath);
            if (!full.StartsWith(root, StringComparison.OrdinalIgnoreCase))
            {
                return null;
            }
            return full
                .Substring(root.Length)
                .TrimStart(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar)
                .Replace('\\', '/');
        }
    }
}
